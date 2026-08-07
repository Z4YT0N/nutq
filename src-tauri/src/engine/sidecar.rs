//! Supervision for the inference sidecars.
//!
//! Both engines are prebuilt `ggml` servers we spawn and talk to over loopback HTTP. Three
//! things make that safe rather than merely convenient:
//!
//! * **An OS-assigned port.** A fixed port is a port another local process can race us to bind,
//!   or send audio to. We ask the OS for a free one per launch.
//! * **A Job Object with kill-on-close.** Without it, a crash of Nutq strands a server holding
//!   ~2.7 GB of VRAM with no owner to shut it down.
//! * **Verified exit before the other engine starts.** Vulkan does not release allocations the
//!   instant a process is asked to quit, and starting the second server too early makes it fail
//!   to allocate on a 6 GB card.

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};

/// How long to wait for a model to load before giving up. Cold-loading a 2 GB GGUF from a
/// spinning-rust-era page cache can genuinely take a while.
const READY_TIMEOUT: Duration = Duration::from_secs(180);

/// How long to wait for a killed sidecar to actually exit and release its GPU memory.
const EXIT_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Sidecar {
    child: Option<Child>,
    pub port: u16,
    pub token: String,
    name: &'static str,
    #[cfg(windows)]
    _job: JobObject,
}

impl Sidecar {
    /// Spawn `program` with `args`, where `args` is built by the caller from the port and token
    /// this function picks.
    pub fn spawn(
        name: &'static str,
        program: &std::path::Path,
        build_args: impl FnOnce(u16, &str) -> Vec<String>,
        log_path: &std::path::Path,
    ) -> Result<Self> {
        let port = free_port().context("finding a free loopback port")?;
        let token = random_token();
        let args = build_args(port, &token);

        let log = std::fs::File::create(log_path)
            .with_context(|| format!("creating {}", log_path.display()))?;
        let errlog = log.try_clone()?;

        #[cfg(windows)]
        let job = JobObject::new().context("creating the job object")?;

        let mut cmd = Command::new(program);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(errlog))
            // Let the sidecar resolve its own DLLs (ggml-*.dll sit beside the exe).
            .current_dir(program.parent().unwrap_or_else(|| std::path::Path::new(".")));

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: a console flashing up on every dictation would be intolerable.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd
            .spawn()
            .with_context(|| format!("spawning {}", program.display()))?;

        #[cfg(windows)]
        job.assign(&child)
            .context("assigning the sidecar to the job object")?;

        Ok(Self {
            child: Some(child),
            port,
            token,
            name,
            #[cfg(windows)]
            _job: job,
        })
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Block until `health_path` answers 200, the process dies, or we time out.
    pub fn wait_until_ready(&mut self, health_path: &str) -> Result<Duration> {
        let started = Instant::now();
        let url = format!("{}{health_path}", self.base_url());
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()?;

        while started.elapsed() < READY_TIMEOUT {
            if let Some(status) = self.exited()? {
                return Err(anyhow!(
                    "{} exited with {status} before becoming ready",
                    self.name
                ));
            }
            if client
                .get(&url)
                .send()
                .is_ok_and(|r| r.status().is_success())
            {
                return Ok(started.elapsed());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Err(anyhow!("{} did not become ready in time", self.name))
    }

    /// `Ok(Some(status))` once the process has exited.
    pub fn exited(&mut self) -> Result<Option<std::process::ExitStatus>> {
        match self.child.as_mut() {
            Some(c) => Ok(c.try_wait()?),
            None => Ok(None),
        }
    }

    /// Stop the sidecar and **wait for it to actually exit**, so its VRAM is free before a
    /// different engine tries to allocate.
    pub fn shutdown(&mut self) -> Result<()> {
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        let _ = child.kill();

        let deadline = Instant::now() + EXIT_TIMEOUT;
        while Instant::now() < deadline {
            if child.try_wait()?.is_some() {
                // Vulkan frees asynchronously; give the driver a moment before the next
                // allocation attempt.
                std::thread::sleep(Duration::from_millis(500));
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(anyhow!("{} did not exit within {EXIT_TIMEOUT:?}", self.name))
    }
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// Ask the OS for an unused loopback port.
///
/// There is a small window between closing this listener and the child binding the port. It is
/// tolerable because the alternative — a fixed port — is *permanently* raceable, and the child
/// failing to bind surfaces as a clean startup error rather than silent misbehaviour.
fn free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

fn random_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    // Two independently seeded hashers give 128 bits of process-local randomness without
    // pulling in an RNG crate. This gates local HTTP access, not anything cryptographic.
    let a = RandomState::new().build_hasher().finish();
    let b = RandomState::new().build_hasher().finish();
    format!("{a:016x}{b:016x}")
}

#[cfg(windows)]
mod job {
    use anyhow::{Context, Result};
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JobObjectExtendedLimitInformation,
    };

    /// Kills every assigned process when the handle closes — including when we crash.
    pub struct JobObject(HANDLE);

    // The handle is only ever used from the owning thread's calls, which are themselves
    // thread-safe Win32 APIs.
    unsafe impl Send for JobObject {}
    unsafe impl Sync for JobObject {}

    impl JobObject {
        pub fn new() -> Result<Self> {
            unsafe {
                let handle = CreateJobObjectW(None, None).context("CreateJobObjectW")?;
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())?,
                )
                .context("SetInformationJobObject")?;
                Ok(Self(handle))
            }
        }

        pub fn assign(&self, child: &Child) -> Result<()> {
            unsafe {
                AssignProcessToJobObject(self.0, HANDLE(child.as_raw_handle()))
                    .context("AssignProcessToJobObject")
            }
        }
    }

    impl Drop for JobObject {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
use job::JobObject;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_port_returns_a_bindable_port() {
        let port = free_port().unwrap();
        assert!(port > 1024);
        // Must be free right after we hand it back.
        TcpListener::bind(("127.0.0.1", port)).expect("port should be free");
    }

    #[test]
    fn tokens_differ_between_launches() {
        let a = random_token();
        let b = random_token();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b, "a per-launch token must not be predictable across launches");
    }
}
