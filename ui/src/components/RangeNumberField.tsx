import type { ReactNode } from "react";

export interface RangeNumberFieldProps {
  id: string;
  label: string;
  unit?: string;
  min: number;
  /** Upper bound for the numeric input; omit to allow any value >= min. */
  max?: number;
  /** Optional slider lower bound; defaults to `min`. */
  sliderMin?: number;
  /** Optional slider upper bound; defaults to `max` (or 100 when both are omitted). */
  sliderMax?: number;
  step?: number;
  value: string;
  onChange: (next: string) => void;
  help?: ReactNode;
  sliderAriaLabel?: string;
}

/** Parse a form number; an empty or non-numeric field is NaN, never 0. */
export function parseFormNumber(text: string): number {
  const trimmed = text.trim();
  return trimmed === "" ? Number.NaN : Number(trimmed);
}

/**
 * Synchronized range slider and compact number input.
 * The slider can use a tighter practical range (`sliderMin`..`sliderMax`) while the numeric input
 * accepts any value within `min`..`max`. While the number field is empty or non-numeric, the
 * slider rests at `sliderMin`.
 */
export function RangeNumberField(props: RangeNumberFieldProps) {
  const {
    id,
    label,
    unit,
    min,
    max,
    sliderMin,
    sliderMax,
    step = 1,
    value,
    onChange,
    help,
    sliderAriaLabel,
  } = props;
  const sMin = sliderMin ?? min;
  const sMax = Math.max(sMin, sliderMax ?? max ?? Math.max(sMin, 100));
  const parsed = parseFormNumber(value);
  const numeric = Number.isFinite(parsed);
  const sliderValue = numeric ? Math.min(sMax, Math.max(sMin, parsed)) : sMin;

  return (
    <div className="field-block">
      <div className="field-label-row">
        <label htmlFor={id}>{label}</label>
        {numeric && (
          <span className="range-number-value">
            {parsed}
            {unit ? ` ${unit}` : ""}
          </span>
        )}
        {help}
      </div>
      <div className="range-number-row">
        <input
          type="range"
          className="range-slider"
          aria-label={sliderAriaLabel ?? `${label} slider`}
          min={sMin}
          max={sMax}
          step={step}
          value={sliderValue}
          aria-valuetext={numeric ? `${parsed}${unit ? ` ${unit}` : ""}` : "no value"}
          onChange={(e) => onChange(e.target.value)}
        />
        <input
          id={id}
          type="number"
          className="range-number-input"
          min={min}
          max={max}
          step={step}
          value={value}
          onChange={(e) => onChange(e.target.value)}
        />
        {unit && (
          <span className="range-number-unit" aria-hidden="true">
            {unit}
          </span>
        )}
      </div>
    </div>
  );
}
