// The panel's shared skeleton (2026-12-25): grey lines where a section's
// rows will be, while its first figures are still being measured, so the
// view keeps its shape instead of saying "Collecting" in words. Screen
// readers hear the label once.

export default function Skeleton({ rows, label }: { rows: number; label: string }) {
  return (
    <div className="skeleton" role="status" aria-label={label} data-skeleton="">
      {Array.from({ length: rows }, (_, i) => (
        <div className="skeleton-row" key={i} aria-hidden="true">
          <span className="skeleton-bar" style={{ width: `${44 - i * 6}%` }} />
          <span className="skeleton-bar short" />
        </div>
      ))}
    </div>
  )
}
