import { getCurrentWindow } from '@tauri-apps/api/window'
import { PillContainer } from './pill/PillContainer'

/**
 * One bundle serves every window; the Tauri window label picks the surface. Keeps the pill's
 * first paint cheap, which matters because it has to appear the instant a field is focused.
 */
export default function App() {
  const label = getCurrentWindow().label

  switch (label) {
    case 'pill':
      return <PillContainer />
    case 'settings':
      return <Placeholder name="الإعدادات" />
    case 'history':
      return <Placeholder name="السجل" />
    default:
      return <Placeholder name={label} />
  }
}

function Placeholder({ name }: { name: string }) {
  return <main style={{ padding: 24, color: '#e8eaed', fontFamily: 'Segoe UI, system-ui' }}>{name}</main>
}
