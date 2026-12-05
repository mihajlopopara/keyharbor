// Keyboard defaults for the fixed-size snapshot dialogs: Enter runs
// the documented default action, and after a phase change the right-most
// enabled footer button gets the focus (it is always the primary action).
import { nextTick, onBeforeUnmount, onMounted } from 'vue'

/** Focuses the right-most enabled footer button of the dialog in `phase`. */
export function focusPrimary(phase: string) {
  nextTick(() => {
    const btns = document.querySelectorAll<HTMLButtonElement>(`[data-kh-dialog-phase="${phase}"] .p-dialog-footer button:not(:disabled)`)
    btns[btns.length - 1]?.focus()
  })
}

/**
 * Window-level Enter handler while the dialog is mounted. Enter on a button
 * or in a textarea keeps its native meaning; `handler` gets the rest.
 */
export function useEnterKey(handler: (e: KeyboardEvent) => void) {
  const on = (e: KeyboardEvent) => {
    if (e.key !== 'Enter' || e.shiftKey || e.altKey || e.isComposing) return
    const t = e.target as HTMLElement | null
    if (t && (t.tagName === 'TEXTAREA' || t.tagName === 'BUTTON' || t.closest('.p-select-overlay, .p-select'))) return
    handler(e)
  }
  onMounted(() => window.addEventListener('keydown', on))
  onBeforeUnmount(() => window.removeEventListener('keydown', on))
}
