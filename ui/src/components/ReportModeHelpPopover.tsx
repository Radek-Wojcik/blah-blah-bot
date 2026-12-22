import { MODE_EXAMPLES, MODE_HELP, MODE_NAMES, REPORT_MODES } from "../report-gate";
import { HelpPopover } from "./HelpPopover";

export interface ReportModeHelpPopoverProps {
  title?: string;
  recommended?: string;
}

/**
 * Help popover for report mode pickers: lists all four modes (auto, fixed, template, by-type)
 * with a one-sentence description and a concrete example for each.
 */
export function ReportModeHelpPopover({
  title = "Report mode",
  recommended = "Auto",
}: ReportModeHelpPopoverProps) {
  const ordered = ["auto", "fixed", "template", "by-type"] as const;
  const modes = ordered.filter((m) => REPORT_MODES.includes(m));
  return (
    <HelpPopover title={title} recommended={recommended}>
      <ul className="mode-help-list">
        {modes.map((m) => (
          <li key={m}>
            <strong>{MODE_NAMES[m]}:</strong> {MODE_HELP[m]}{" "}
            <span className="muted">{MODE_EXAMPLES[m]}</span>
          </li>
        ))}
      </ul>
    </HelpPopover>
  );
}
