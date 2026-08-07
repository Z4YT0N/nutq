import s from './page.module.css'

export function Help() {
  return (
    <main className={s.page} dir="rtl">
      <header className={s.header}>
        <h1 className={s.title}>نُطق — مساعدة</h1>
      </header>

      <section className={s.section}>
        <h2 className={s.sectionTitle}>إزاي تكتب بصوتك</h2>

        <div className={s.row}>
          <div className={s.rowText}>
            <span className={s.label}>امسك المفاتيح واتكلم</span>
            <span className={s.hint}>
              امسك المفاتيح، اتكلم، سيبها. بيشتغل في أي مكان — حتى لو الزرار العائم مظهرش.
            </span>
          </div>
          <div className={s.control}>
            <code className={s.chord}>Left Ctrl + Left Win</code>
          </div>
        </div>

        <div className={s.row}>
          <div className={s.rowText}>
            <span className={s.label}>أو دوس على أي خانة كتابة</span>
            <span className={s.hint}>
              هيظهر شريط صغير جنبها. دوس على المايك، وهو هيقلب مربع أحمر وهو بيسمع.
            </span>
          </div>
        </div>
      </section>

      <section className={s.section}>
        <h2 className={s.sectionTitle}>تعرف إنه بيسجل إزاي</h2>

        <div className={s.row}>
          <div className={s.rowText}>
            <span className={s.label}>الشريط نفسه</span>
            <span className={s.hint}>
              الزرار بيبقى أحمر بحلقة بتتوسّع، والكلمة بتقول «بيسمع…»، ومؤشر الصوت بيتحرّك مع
              كلامك — لو واقف يبقى المايك مش سامع حاجة.
            </span>
          </div>
        </div>

        <div className={s.row}>
          <div className={s.rowText}>
            <span className={s.label}>أيقونة الـ tray</span>
            <span className={s.hint}>
              بتتحوّل لمايك أحمر بحلقة وهو بيسجل، وأخضر وهو بيفرّغ. دي الحاجة الوحيدة اللي
              بتشوفها دايماً حتى لو الشريط مخفي.
            </span>
          </div>
        </div>
      </section>

      <section className={s.section}>
        <h2 className={s.sectionTitle}>حاجات مقصودة</h2>

        <div className={s.row}>
          <div className={s.rowText}>
            <span className={s.label}>مفيش علامات ترقيم</span>
            <span className={s.hint}>
              الموديل مابيحطش فواصل ولا نقط. ده النص الخام زي ما هو، من غير أي تعديل.
            </span>
          </div>
        </div>

        <div className={s.row}>
          <div className={s.rowText}>
            <span className={s.label}>مش بيكتب في الترمنال لوحده</span>
            <span className={s.hint}>
              اللزق في الشِل معناه تنفيذ اللي اتلزق، فلازم تفعّلها بنفسك من الإعدادات.
            </span>
          </div>
        </div>

        <div className={s.row}>
          <div className={s.rowText}>
            <span className={s.label}>مش بيكتب في نوافذ الأدمن</span>
            <span className={s.hint}>
              ويندوز بيمنع أي برنامج عادي إنه يبعت كتابة لنافذة شغالة بصلاحيات أعلى منه.
            </span>
          </div>
        </div>

        <div className={s.row}>
          <div className={s.rowText}>
            <span className={s.label}>٢٨ ثانية لكل تسجيل</span>
            <span className={s.hint}>
              مساحة الموديل ٣٠ ثانية. تقطيع التسجيلات الطويلة لسه مانزلش عشان التقطيع الساذج
              بيضيّع كلمات عند الحدود.
            </span>
          </div>
        </div>

        <div className={s.row}>
          <div className={s.rowText}>
            <span className={s.label}>لو بدّلت النافذة وهو بيفرّغ</span>
            <span className={s.hint}>
              مش هيكتب في المكان الجديد. هيسيبلك النص في الشريط مع زراير نسخ ولصق — عشان
              كلامك مايروحش في شات غلط.
            </span>
          </div>
        </div>
      </section>

      <section className={s.section}>
        <h2 className={s.sectionTitle}>كل حاجة محلية</h2>
        <p className={s.hint} style={{ lineHeight: 1.7 }}>
          الصوت مابيخرجش من الجهاز خالص. الموديل بيشتغل على كارت الشاشة عندك، ومفيش أي API keys
          ولا اشتراكات. السجل مقفول افتراضياً، والنصوص اللي بتمليها مابتتكتبش في اللوج ولا بتدخل
          سجل الحافظة بتاع ويندوز.
        </p>
      </section>
    </main>
  )
}
