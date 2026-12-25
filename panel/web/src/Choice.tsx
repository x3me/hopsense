/**
 * One choice among a few, drawn by the panel the way the history's range is
 * (2026-10-16). A `<select>` opened its list in the system's own menu (GTK
 * on Linux, AppKit on a Mac), in the system's font and colours, which no
 * stylesheet reaches. Each segment is a radio laid invisibly over it, so
 * the keyboard and a screen reader still have a radio group.
 */
export function Choice<T extends string | number>({ label, name, options, value, onChange, disabled, pairs }: { label: string; name: string; options: [T, string][]; value: T; onChange: (v: T) => void; disabled: boolean; pairs?: boolean }) {
  return <div className="support-choice"><span id={`${name}-label`}>{label}</span>
    <div className={pairs ? 'choice-control pairs' : 'choice-control'} role="radiogroup" aria-labelledby={`${name}-label`}>
      {options.map(([v, text]) => <label key={v}><input type="radio" name={name} checked={value === v} onChange={() => onChange(v)} disabled={disabled} /><span>{text}</span></label>)}
    </div>
  </div>
}
