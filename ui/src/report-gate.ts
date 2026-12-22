import { INBOX_CYCLE_ID } from "./cycles";
import type {
  CycleListItem,
  DetailLevel,
  LanguageSetting,
  LastReport,
  ReportChoice,
  ReportDefaults,
  ReportMode,
} from "./ipc/types";

export const REPORT_MODES: ReportMode[] = ["fixed", "template", "auto", "by-type"];

export const DETAIL_LEVELS: DetailLevel[] = ["short", "standard", "detailed"];

export const DETAIL_LEVEL_LABELS: Record<DetailLevel, string> = {
  short: "Short",
  standard: "Standard",
  detailed: "Detailed",
};

/** One sentence each: what the mode does. Shown in the recorder, draft editor and project settings. */
export const MODE_HELP: Record<ReportMode, string> = {
  fixed: "Built-in sections: decisions, tasks, open topics, notes, ideas and budgets.",
  template: "Sections come from a template of the project; the model puts each item in one.",
  auto: "The model proposes sections for this meeting and reuses the project's learned style when available.",
  "by-type": "The meeting type picks a template of the project automatically.",
};

/** One concrete example per report mode, shown in report mode help popovers. */
export const MODE_EXAMPLES: Record<ReportMode, string> = {
  auto: "Example: a recurring sprint sync learns sections like Progress, Blockers and Next steps from your last 3 meetings.",
  fixed:
    "Example: every meeting uses the same headings (Decisions, Tasks, Open topics, Notes, Ideas, Budgets).",
  template:
    "Example: every meeting uses your custom 'review' template with Progress and Risks sections.",
  "by-type":
    "Example: choosing 'budget' uses the budget-review template, while 'technical' uses the default template.",
};

export const MODE_NAMES: Record<ReportMode, string> = {
  fixed: "Fixed",
  template: "Template",
  auto: "Auto",
  "by-type": "By type",
};

/** What the gate form holds. An empty `mode` is "not chosen yet". */
export interface GateForm {
  cycleId: string;
  mode: ReportMode | "";
  template: string;
  meetingType: string;
  /** Empty means the cycle's own setting. */
  outputLanguage: LanguageSetting | "";
  /** Empty means the cycle's own detail level setting. */
  detailLevel: DetailLevel | "";
}

export const EMPTY_FORM: GateForm = {
  cycleId: "",
  mode: "",
  template: "",
  meetingType: "",
  outputLanguage: "",
  detailLevel: "",
};

/** The form a cycle's defaults give, with the last choice for this cycle taking precedence. */
export function formFromDefaults(d: ReportDefaults): GateForm {
  const last = d.last;
  return {
    cycleId: d.cycleId,
    mode: last?.mode ?? d.defaultMode,
    template: last?.template ?? d.defaultTemplate,
    meetingType: last?.meetingType ?? d.defaultMeetingType ?? "",
    outputLanguage: "",
    detailLevel: "",
  };
}

/** Why the form cannot start a recording, or null when it can. */
export function validateGate(form: GateForm, d: ReportDefaults | null): string | null {
  if (form.cycleId === "") return "Choose a project.";
  if (d === null || d.cycleId !== form.cycleId) return "Loading the project…";
  if (form.mode === "") return "Choose a report mode.";
  if (form.mode === "template") {
    if (form.template === "") return "Choose a template.";
    if (!d.templates.some((t) => t.name === form.template))
      return `The project has no template named ${form.template}.`;
  }
  if (form.mode === "by-type") {
    if (d.meetingTypes.length === 0)
      return "This project defines no meeting types. Add one in the project settings.";
    if (form.meetingType === "") return "Choose the meeting type.";
    if (!d.meetingTypes.some((t) => t.name === form.meetingType))
      return `The project does not define the meeting type ${form.meetingType}.`;
  }
  return null;
}

/** The choice sent to `startRecording`; only the fields the mode uses are set. */
export function toReportChoice(form: GateForm): ReportChoice {
  if (form.mode === "") throw new Error("no report mode chosen");
  return {
    cycleId: form.cycleId,
    mode: form.mode,
    ...(form.mode === "template" ? { template: form.template } : {}),
    ...(form.mode === "by-type" ? { meetingType: form.meetingType } : {}),
    ...(form.outputLanguage === "" ? {} : { outputLanguage: form.outputLanguage }),
    ...(form.detailLevel === "" ? {} : { detailLevel: form.detailLevel }),
  };
}

/** The last report when it is still usable: its cycle exists and has no issues. */
export function usableLast(
  last: LastReport | null | undefined,
  cycles: CycleListItem[],
): LastReport | null {
  if (!last) return null;
  return cycles.some((c) => c.id === last.cycleId && c.valid) ? last : null;
}

/**
 * The cycle the gate starts with: the last used one, else the Inbox (the default target of a
 * one-off recording), else the only valid one, else none.
 */
export function initialCycleId(
  last: LastReport | null | undefined,
  cycles: CycleListItem[],
): string {
  const usable = usableLast(last, cycles);
  if (usable) return usable.cycleId;
  if (cycles.some((c) => c.id === INBOX_CYCLE_ID && c.valid)) return INBOX_CYCLE_ID;
  const valid = cycles.filter((c) => c.valid);
  return valid.length === 1 ? valid[0].id : "";
}

/** A readable text for a refusal of the backend at the gate. */
export function gateMessage(code: string | undefined, message: string): string {
  if (code === "report_mode_required")
    return `The recording was not started: ${message.replace(/\.$/, "")}.`;
  if (code === "cycle_invalid") return `This project cannot be used until it is fixed: ${message}`;
  return message;
}
