/** The colours an assistant (and a preset) can wear on its chip. The server
 *  accepts only these for a preset. */
export const ASSISTANT_COLORS: { value: string; label: string }[] = [
  { value: '#3b82f6', label: 'Blue' },
  { value: '#10b981', label: 'Green' },
  { value: '#f59e0b', label: 'Amber' },
  { value: '#ef4444', label: 'Red' },
  { value: '#8b5cf6', label: 'Violet' },
  { value: '#ec4899', label: 'Pink' },
  { value: '#14b8a6', label: 'Teal' },
  { value: '#64748b', label: 'Slate' },
]

/** A colour from the list above, or the first one when `c` is not on it
 *  (a catalog preset can carry any #rrggbb). */
export function paletteColor(c: string | null | undefined): string {
  const lower = (c ?? '').toLowerCase()
  return ASSISTANT_COLORS.find((x) => x.value === lower)?.value ?? ASSISTANT_COLORS[0].value
}
