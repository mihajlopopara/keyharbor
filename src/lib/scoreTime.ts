// Sorted-set scores as dates: scores are often Unix timestamps (delayed jobs,
// schedules, rate limits). The view is a display choice only; the raw score
// is always kept for editing and shown on hover.

export type ScoreView = 'number' | 'auto' | 'seconds' | 'ms'

export const SCORE_VIEWS: { value: ScoreView; label: string; hint: string }[] = [
  { value: 'auto', label: 'Auto', hint: 'Dates when a score looks like a Unix time (seconds or ms), numbers otherwise' },
  { value: 'number', label: 'Number', hint: 'Scores as the server sends them' },
  { value: 'seconds', label: 'Date (s)', hint: 'Every score as Unix seconds' },
  { value: 'ms', label: 'Date (ms)', hint: 'Every score as Unix milliseconds' },
]

// Plausible timestamp ranges for "auto": years 2001–2103.
const SEC_MIN = 1e9
const SEC_MAX = 4.2e9
const MS_MIN = 1e12
const MS_MAX = 4.2e12

/** Unit a score is read as under `view`, or null to show the number. */
export function scoreUnit(score: string, view: ScoreView): 'seconds' | 'ms' | null {
  if (view === 'number') return null
  const n = Number(score)
  if (!Number.isFinite(n)) return null
  if (view === 'seconds' || view === 'ms') return view
  if (n >= SEC_MIN && n < SEC_MAX) return 'seconds'
  if (n >= MS_MIN && n < MS_MAX) return 'ms'
  return null
}

const pad = (n: number, w = 2) => String(n).padStart(w, '0')

/** Local `YYYY-MM-DD HH:mm:ss` (+ `.SSS` when the timestamp has milliseconds). */
export function formatDate(ms: number): string {
  const d = new Date(ms)
  if (Number.isNaN(d.getTime())) return 'invalid date'
  const base = `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`
  return ms % 1000 ? `${base}.${pad(d.getMilliseconds(), 3)}` : base
}

/** "in 5m", "3h ago", "now". */
export function relative(ms: number, nowMs: number): string {
  const s = Math.round((ms - nowMs) / 1000)
  const a = Math.abs(s)
  if (a < 1) return 'now'
  const v = a < 60 ? `${a}s` : a < 3600 ? `${Math.floor(a / 60)}m` : a < 86400 ? `${Math.floor(a / 3600)}h` : `${Math.floor(a / 86400)}d`
  return s > 0 ? `in ${v}` : `${v} ago`
}

export interface ScoreText {
  /** Main text: the date, or the score as the server sent it. */
  text: string
  /** Relative time for dates ("in 5m"), else empty. */
  hint: string
  /** Hover: raw score and how it was read. */
  title: string
  isDate: boolean
}

export function formatScore(score: string, view: ScoreView, nowMs: number): ScoreText {
  const unit = scoreUnit(score, view)
  if (!unit) return { text: score, hint: '', title: score, isDate: false }
  const ms = unit === 'seconds' ? Number(score) * 1000 : Number(score)
  return { text: formatDate(ms), hint: relative(ms, nowMs), title: `${score} (Unix ${unit === 'seconds' ? 'seconds' : 'milliseconds'})`, isDate: true }
}
