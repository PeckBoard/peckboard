import { ASSISTANT_COLORS } from './assistantColors'

interface Props {
  value: string
  onChange: (value: string) => void
  /** Id of the visible label naming the group. */
  labelledBy: string
  /** Swatch test ids are `<prefix>-<colour>`; a stacked dialog needs its
   *  own prefix so the ids stay unique on the page. */
  testIdPrefix: string
}

/** The colour swatches of the assistant dialog and the preset editor. */
export default function AssistantColorPicker({ value, onChange, labelledBy, testIdPrefix }: Props) {
  return (
    <div className="assistant-color-row" role="radiogroup" aria-labelledby={labelledBy}>
      {ASSISTANT_COLORS.map((c) => (
        <button
          key={c.value}
          type="button"
          role="radio"
          aria-checked={value === c.value}
          aria-label={c.label}
          title={c.label}
          className="assistant-color-swatch"
          style={{ background: c.value }}
          data-testid={`${testIdPrefix}-${c.label.toLowerCase()}`}
          onClick={() => onChange(c.value)}
        />
      ))}
    </div>
  )
}
