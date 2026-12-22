/**
 * In-memory cycle repositories for the mock backend: the fictional NOMAD cycle, validation with
 * the rules and issue paths of `cycle.schema.json` and `cycle.rs`, templates, the report mode
 * gate and participants. No files and no Git.
 */
import { INBOX_CYCLE_NAME, githubPathProblem, isInboxCycle } from "../cycles";
import { resolvePublishRule } from "../publish";
import { DEFAULT_TEMPLATE_TEXT, PLACEHOLDERS, validateTemplateDto } from "./mock-render";
import { IDENTIFIER, fail } from "./mock-util";
import type {
  AddRepoRequest,
  CycleDetails,
  CycleDto,
  CycleIssue,
  CycleListItem,
  CycleParticipant,
  CycleRepoView,
  CycleTargets,
  DetailLevel,
  EffectivePublishRule,
  GlobalPublishRules,
  LastReport,
  PublishMode,
  PublishTargetName,
  PullResult,
  ReportChoice,
  ReportDefaults,
  ReportMode,
  SaveCycleResult,
  TemplateCheck,
  TemplateDto,
  TemplateSummary,
  Topic,
} from "./types";

/** The date of the mock's "today": a pull brings a clone up to it. */
export const MOCK_TODAY = "2026-11-13";

const MODES: ReportMode[] = ["fixed", "template", "auto", "by-type"];
const LANGS = ["auto", "pl", "en"];
const DETAIL_LEVELS: DetailLevel[] = ["short", "standard", "detailed"];
const PUBLISH = ["auto", "on-approval", "off"];
const GITHUB_LOGIN = /^[A-Za-z0-9][A-Za-z0-9-]*$/;
const SNOWFLAKE = /^[0-9]{1,25}$/;
const CREDENTIAL = /^cred:[A-Za-z0-9][A-Za-z0-9_./-]*$/;
const NOTION_ID =
  /^[0-9a-fA-F]{8}-?[0-9a-fA-F]{4}-?[0-9a-fA-F]{4}-?[0-9a-fA-F]{4}-?[0-9a-fA-F]{12}$/;

const BAD_ID = "must start with a letter or digit and contain only letters, digits, - and _";

/** Schema, semantic and template checks of `cycle.yaml` (`Cycle::validate`). */
export function validateCycle(c: CycleDto, templates: string[]): CycleIssue[] {
  const issues: CycleIssue[] = [];
  const add = (path: string, message: string) => issues.push({ path, message });
  if (!IDENTIFIER.test(c.id)) add("id", `the project id ${BAD_ID}`);
  if (c.name.trim() === "") add("name", "the name must not be empty");
  if (!LANGS.includes(c.languages.asr)) add("languages.asr", "must be auto, pl or en");
  if (!LANGS.includes(c.languages.output)) add("languages.output", "must be auto, pl or en");
  const firstId = new Map<string, number>();
  const firstName = new Map<string, number>();
  c.participants.forEach((p, i) => {
    const at = `participants[${i}]`;
    if (p.id === "") add(`${at}.id`, "the participant id must not be empty");
    else if (!IDENTIFIER.test(p.id)) add(`${at}.id`, `the id "${p.id}" ${BAD_ID}`);
    if (p.name.trim() === "") add(`${at}.name`, "a participant needs a name");
    if (p.github !== undefined && p.github !== "" && !GITHUB_LOGIN.test(p.github))
      add(`${at}.github`, `"${p.github}" is not a GitHub login`);
    if (p.discord) {
      const { userId, roleId } = p.discord;
      if ((userId === undefined) === (roleId === undefined))
        add(`${at}.discord`, "give exactly one of user_id and role_id");
      if (userId !== undefined && !SNOWFLAKE.test(userId))
        add(`${at}.discord.user_id`, `"${userId}" is not a Discord id (digits only)`);
      if (roleId !== undefined && !SNOWFLAKE.test(roleId))
        add(`${at}.discord.role_id`, `"${roleId}" is not a Discord id (digits only)`);
    }
    const seenId = firstId.get(p.id);
    if (seenId !== undefined) {
      add(`${at}.id`, `duplicate participant id "${p.id}" (first used at participants[${seenId}])`);
    } else {
      firstId.set(p.id, i);
    }
    const key = p.name.trim().toLowerCase();
    if (key !== "") {
      const seenName = firstName.get(key);
      if (seenName !== undefined)
        add(
          `${at}.name`,
          `the name "${p.name}" is used twice (first at participants[${seenName}])`,
        );
      else firstName.set(key, i);
    }
  });
  c.glossary.forEach((g, i) => {
    if (g.term.trim() === "") add(`glossary[${i}].term`, "the term must not be empty");
  });
  const r = c.report;
  if (!MODES.includes(r.defaultMode)) add("report.default_mode", "unknown report mode");
  if (!IDENTIFIER.test(r.defaultTemplate))
    add("report.default_template", `the template name ${BAD_ID}`);
  const has = (name: string) => templates.includes(name);
  for (const [kind, template] of Object.entries(r.byType)) {
    if (!IDENTIFIER.test(kind)) add(`report.by_type.${kind}`, `the meeting type ${BAD_ID}`);
    else if (!IDENTIFIER.test(template))
      add(`report.by_type.${kind}`, `the template name ${BAD_ID}`);
  }
  if (
    (r.defaultMode === "template" || r.defaultMode === "by-type") &&
    IDENTIFIER.test(r.defaultTemplate) &&
    !has(r.defaultTemplate)
  )
    add(
      "report.default_template",
      `template "${r.defaultTemplate}" does not exist in templates/ but the default mode is ${r.defaultMode}`,
    );
  for (const [kind, template] of Object.entries(r.byType)) {
    if (IDENTIFIER.test(template) && !has(template))
      add(`report.by_type.${kind}`, `template "${template}" does not exist in templates/`);
  }
  const t = c.targets;
  if (t.github) {
    const pathProblem = githubPathProblem(t.github.path);
    if (pathProblem) add("targets.github.path", pathProblem);
    if (t.github.publish !== undefined && !PUBLISH.includes(t.github.publish))
      add("targets.github.publish", "unknown publish rule");
  }
  if (t.discord) {
    if (t.discord.webhook !== undefined && !CREDENTIAL.test(t.discord.webhook))
      add(
        "targets.discord.webhook",
        "must be a reference such as cred:discord/nomad; a webhook address is never stored in the repository",
      );
    const bot = t.discord.bot;
    if (t.discord.webhook === undefined && bot === undefined)
      add("targets.discord", "give exactly one of webhook and bot");
    if (t.discord.webhook !== undefined && bot !== undefined)
      add("targets.discord", "give exactly one of webhook and bot, not both");
    if (bot !== undefined) {
      if (!CREDENTIAL.test(bot.token))
        add(
          "targets.discord.bot.token",
          "must be a reference such as cred:discord-bot/nomad; a bot token is never stored in the repository",
        );
      if (!SNOWFLAKE.test(bot.guild))
        add("targets.discord.bot.guild", `"${bot.guild}" is not a Discord id (digits only)`);
      if (!SNOWFLAKE.test(bot.channel))
        add("targets.discord.bot.channel", `"${bot.channel}" is not a Discord id (digits only)`);
    }
    if (t.discord.publish !== undefined && !PUBLISH.includes(t.discord.publish))
      add("targets.discord.publish", "unknown publish rule");
    if (t.discord.template !== undefined && !IDENTIFIER.test(t.discord.template))
      add("targets.discord.template", `the template name ${BAD_ID}`);
  }
  if (t.notion) {
    if (!CREDENTIAL.test(t.notion.token))
      add(
        "targets.notion.token",
        "must be a reference such as cred:notion/nomad; a token is never stored in the repository",
      );
    if (t.notion.database.trim() === "")
      add("targets.notion.database", "the database must not be empty");
    else if (!NOTION_ID.test(t.notion.database.trim()))
      add("targets.notion.database", "is not a Notion database id (32 hexadecimal digits)");
    if (t.notion.dataSource !== undefined && !NOTION_ID.test(t.notion.dataSource))
      add("targets.notion.data_source", "is not a Notion data source id (32 hexadecimal digits)");
    if (t.notion.publish !== undefined && !PUBLISH.includes(t.notion.publish))
      add("targets.notion.publish", "unknown publish rule");
    const props = t.notion.properties;
    if (props.status && !props.statusValue)
      add("targets.notion.properties.status_value", "give the status a new page gets");
  }
  return issues;
}

/** Like the Rust conversion: empty optional strings are dropped, map entries sorted. */
function normalize(dto: CycleDto): CycleDto {
  const c = structuredClone(dto);
  c.name = c.name.trim();
  for (const p of c.participants) {
    p.name = p.name.trim();
    if (!p.github) delete p.github;
  }
  for (const g of c.glossary) if (!g.hint) delete g.hint;
  c.report.byType = Object.fromEntries(
    Object.entries(c.report.byType).sort(([a], [b]) => a.localeCompare(b)),
  );
  if (c.report.followStyle === undefined) c.report.followStyle = true;
  if (c.report.detailLevel === undefined) c.report.detailLevel = "standard";
  // Like the backend: an explicit reset clears the style whatever the form still carries.
  const reset = c.report.resetStyle === true;
  delete c.report.resetStyle;
  if (
    reset ||
    c.report.style === null ||
    (c.report.style !== undefined &&
      (c.report.style.sections?.length ?? 0) === 0 &&
      !c.report.style.itemStyle?.trim())
  ) {
    delete c.report.style;
  }
  if (c.targets.discord && !c.targets.discord.template) delete c.targets.discord.template;
  const notion = c.targets.notion;
  if (notion) {
    // Like `NotionPropertiesDto` into `NotionProperties`: an empty name is no name.
    const props = notion.properties;
    props.title = props.title.trim() === "" ? "Name" : props.title;
    props.key = props.key.trim() === "" ? "BBB key" : props.key;
    for (const field of ["assignee", "due", "status", "statusValue", "meeting", "cycle"] as const)
      if (props[field] !== undefined && props[field]!.trim() === "") delete props[field];
    if (notion.dataSource !== undefined && notion.dataSource.trim() === "")
      delete notion.dataSource;
  }
  return c;
}

function emptyCycle(id: string, name: string): CycleDto {
  return {
    id,
    name,
    languages: { asr: "auto", output: "auto" },
    participants: [],
    glossary: [],
    report: {
      defaultMode: "fixed",
      defaultTemplate: "default",
      instruction: "",
      byType: {},
      followStyle: true,
    },
    targets: {},
  };
}

function person(
  id: string,
  name: string,
  github?: string,
  discord?: CycleParticipant["discord"],
): CycleParticipant {
  return { id, name, ...(github ? { github } : {}), ...(discord ? { discord } : {}) };
}

/** The fictional cycle of the demo data set. */
export function demoCycle(): CycleDto {
  return {
    id: "NOMAD",
    name: "Nomad rover",
    languages: { asr: "auto", output: "auto" },
    participants: [
      person("alex", "Alex Demo", "alex-demo", { userId: "000000000000000001" }),
      person("jan", "Jan Demo", "jan-demo"),
      person("kasia", "Kasia Demo", "kasia-demo", { userId: "000000000000000003" }),
      person("piotr", "Piotr Demo", undefined, { roleId: "000000000000000004" }),
    ],
    glossary: [{ term: "CAN bus" }, { term: "GNSS", hint: "positioning module" }],
    report: {
      defaultMode: "fixed",
      defaultTemplate: "default",
      instruction: "Group tasks by person, keep it short.",
      byType: { budget: "budget-review", casual: "default", technical: "default" },
      followStyle: true,
    },
    targets: {
      // GitHub follows the global rule; Discord keeps its own, as a project from before the global
      // rules would.
      github: { path: "meetings" },
      discord: { webhook: "cred:discord/nomad", publish: "on-approval" },
    },
  };
}

const BUDGET_REVIEW: TemplateDto = {
  name: "budget-review",
  sections: [
    {
      id: "spending",
      title: "Spending",
      description: "Money spent or committed since the last review",
    },
    { id: "forecast", title: "Forecast and risks", description: "What may change the budget" },
    { id: "decisions", title: "Decisions", description: "Purchases and approvals" },
  ],
  body: "# {title}\n\n{date} · {participants}\n\n{summary_section}\n\n{sections}\n\n---\n[Full transcript]({transcript_link})\n",
};

const DEFAULT_TEMPLATE: TemplateDto = {
  name: "default",
  sections: [],
  body: DEFAULT_TEMPLATE_TEXT,
};

interface Entry {
  repoId: string;
  cycle: CycleDto;
  templates: Map<string, TemplateDto>;
  topics: Topic[];
}

interface RepoState extends CycleRepoView {
  /** Pulling this repository fails (the mock's way to show the offline state). */
  failing?: boolean;
}

export type RecordingReport = {
  cycleId: string | null;
  mode: ReportMode | null;
  template: string | null;
  meetingType: string | null;
  outputLanguage: string | null;
  detailLevel: DetailLevel | null;
};

export const DEFAULT_REPO_ID = "local";

/** The fictional GitHub repository the demo cycle repository publishes to. */
export const DEMO_GITHUB_REPO = "demo-org/nomad-cycles";

/** The id a name or an address is turned into, e.g. `https://x/team-cycles.git` to `team-cycles`. */
export function slug(source: string, taken: string[], fallback: string): string {
  const last =
    source
      .replace(/[/\\]+$/, "")
      .split(/[/\\:]/)
      .pop() ?? source;
  const stem = last.endsWith(".git") ? last.slice(0, -4) : last;
  const base =
    stem
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "") || fallback;
  let id = base;
  let n = 2;
  while (taken.some((t) => t.toLowerCase() === id)) {
    id = `${base}-${n}`;
    n += 1;
  }
  return id;
}

export interface CycleStore {
  listCycles(): CycleListItem[];
  listRepos(): CycleRepoView[];
  repoCount(): number;
  getCycle(id: string): CycleDetails;
  createCycle(id: string, name: string, repoId?: string): CycleDetails;
  saveCycle(dto: CycleDto): SaveCycleResult;
  deleteCycle(id: string): void;
  listTemplates(cycleId: string): TemplateSummary[];
  getTemplate(cycleId: string, name: string): TemplateDto;
  saveTemplate(cycleId: string, t: TemplateDto): TemplateCheck;
  validateTemplate(t: TemplateDto): TemplateCheck;
  addRepo(req: AddRepoRequest): CycleRepoView;
  pullRepo(repoId: string): PullResult;
  reportDefaults(cycleId: string): ReportDefaults;
  /** The gate: validates a choice and returns what the recording keeps. */
  validateReport(choice: Partial<ReportChoice>): RecordingReport;
  /** `useLast` makes a missing choice the last one, like `start_recording` does. */
  resolveChoice(sent: ReportChoice | undefined, useLast: boolean): RecordingReport;
  lastReport(): LastReport | null;
  setLastReport(last: LastReport | null): void;
  cycle(id: string): CycleDto | null;
  template(cycleId: string, name: string): TemplateDto | null;
  participants(cycleId: string): CycleParticipant[];
  /** Adds a person (or finds the one with the same name) and returns the participant id. */
  addParticipant(cycleId: string, name: string): string;
  renameParticipant(cycleId: string, id: string, name: string): void;
  removeParticipant(cycleId: string, id: string): void;
  /** The topics of the cycle as `topics.yaml` of the local clone has them. */
  topics(cycleId: string): Topic[];
  setTopics(cycleId: string, topics: Topic[]): void;
  /** The registered repository a cycle lives in. */
  repoOf(cycleId: string): CycleRepoView;
  /**
   * Sets `targets.<target>.publish` and nothing else, as `set_target_rule` does: a cycle without
   * a GitHub target gets one with the default folder; Discord and Notion need a target. `null`
   * removes the key (the project uses the global rule again).
   */
  setTargetRule(cycleId: string, target: string, mode: PublishMode | null): CycleTargets;
  /** The global "When to publish" rules of the preferences. */
  globalPublishRules(): GlobalPublishRules;
  setGlobalPublishRule(target: string, mode: PublishMode): GlobalPublishRules;
  /** The rule in force for each target the cycle has, and where it comes from. */
  effectiveRules(cycleId: string): EffectivePublishRule[];
  /** Links a repository to a GitHub repository (`owner/name`) and API address; empty clears. */
  setGithubRepo(repoId: string, githubRepo?: string, githubApi?: string): CycleRepoView;
}

/**
 * The GitHub repository and API a registered repository publishes to (lower case), like the
 * backend: `githubRepo`, else a github.com remote; null when it is not linked.
 */
export function githubIdentity(repo: {
  githubRepo?: string | null;
  githubApi?: string | null;
  remote: string | null;
}): string | null {
  const api = repo.githubApi || "https://api.github.com";
  const named = (repo.githubRepo ?? "").trim();
  if (named) return `${named.toLowerCase()}@${api}`;
  const m = /^https:\/\/github\.com\/([^/\s]+)\/([^/\s]+?)(?:\.git)?\/?$/i.exec(repo.remote ?? "");
  return m ? `${m[1]}/${m[2]}`.toLowerCase() + `@${api}` : null;
}

/** Like the backend: the Inbox has no publishing targets and follows no learned style. */
function enforceInboxRules(cycle: CycleDto): void {
  cycle.targets = {};
  cycle.report.followStyle = false;
  cycle.report.style = null;
}

export function createCycleStore(): CycleStore {
  const repos: RepoState[] = [
    {
      id: DEFAULT_REPO_ID,
      path: "C:\\Users\\demo\\AppData\\Roaming\\BlahBlahBot\\cycles",
      remote: null,
      kind: "local",
      available: true,
      stateAsOf: null,
      offline: false,
      lastError: null,
    },
    {
      id: "team-cycles",
      path: "C:\\Users\\demo\\AppData\\Roaming\\BlahBlahBot\\clones\\team-cycles",
      remote: "https://git.example.org/team/team-cycles.git",
      kind: "clone",
      githubRepo: DEMO_GITHUB_REPO,
      githubApi: null,
      available: true,
      stateAsOf: "2026-11-12",
      offline: false,
      lastError: null,
    },
  ];
  const entries = new Map<string, Entry>();
  const templatesOf = (...ts: TemplateDto[]) =>
    new Map(ts.map((t) => [t.name, structuredClone(t)]));
  entries.set("NOMAD", {
    repoId: "team-cycles",
    cycle: demoCycle(),
    templates: templatesOf(DEFAULT_TEMPLATE, BUDGET_REVIEW),
    topics: [
      { id: "t-1", text: "Decide the rover wheel size", status: "open", openedIn: "2026-11-06" },
      {
        id: "t-2",
        text: "Order the battery",
        status: "closed",
        openedIn: "2026-11-06",
        closedIn: "2026-11-13",
      },
    ],
  });
  // A broken cycle stays listed, with its issues, and cannot be used for a recording.
  const broken = emptyCycle("OLDPROJ", "Old project");
  broken.participants = [person("sam", "Sam Sample"), person("sam", "Samuel Sample")];
  entries.set("OLDPROJ", {
    repoId: "team-cycles",
    cycle: broken,
    templates: templatesOf(DEFAULT_TEMPLATE),
    topics: [],
  });
  const sandbox = emptyCycle("SANDBOX", "Sandbox");
  sandbox.participants = [person("mira", "Mira Demo")];
  entries.set("SANDBOX", {
    repoId: DEFAULT_REPO_ID,
    cycle: sandbox,
    templates: templatesOf(DEFAULT_TEMPLATE),
    topics: [],
  });
  let last: LastReport | null = { cycleId: "NOMAD", mode: "fixed" };
  let globalRules: GlobalPublishRules = {
    github: "on-approval",
    discord: "on-approval",
    notion: "on-approval",
  };

  const repoOf = (id: string): RepoState =>
    repos.find((r) => r.id === id) ??
    fail("not_found", "this project repository is not registered");
  const entryOf = (id: string): Entry =>
    entries.get(id) ?? fail("not_found", `the project ${id} is not in any registered repository`);
  const issuesOf = (e: Entry) => validateCycle(e.cycle, [...e.templates.keys()]);

  const summaries = (e: Entry): TemplateSummary[] =>
    [...e.templates.values()]
      .sort((a, b) => a.name.localeCompare(b.name))
      .map((t) => ({ name: t.name, sections: structuredClone(t.sections) }));

  const details = (e: Entry): CycleDetails => {
    const repo = repoOf(e.repoId);
    const issues = issuesOf(e);
    return {
      cycle: structuredClone(e.cycle),
      repoId: e.repoId,
      valid: issues.length === 0,
      issues,
      templates: summaries(e),
      topics: structuredClone(e.topics),
      meetingTypes: Object.keys(e.cycle.report.byType).sort(),
      stateAsOf: repo.stateAsOf,
      offline: repo.offline,
    };
  };

  const check = (issues: CycleIssue[], saved: boolean): TemplateCheck => ({
    valid: issues.length === 0,
    saved,
    issues,
    placeholders: [...PLACEHOLDERS],
  });

  /** The cycle when it has no issues; else `cycle_invalid` (the gate turns that into its own code). */
  const validCycle = (id: string, code: "cycle_invalid" | "report_mode_required"): Entry => {
    const e = entries.get(id);
    if (!e) fail("report_mode_required", `the project ${id} does not exist`);
    const first = issuesOf(e)[0];
    if (first)
      fail(code, `the project cannot be used until it is fixed: ${first.path}: ${first.message}`);
    return e;
  };

  const gate = (message: string): never => fail("report_mode_required", message);

  const store: CycleStore = {
    listCycles: () =>
      [...entries.entries()]
        .map(([id, e]): CycleListItem => {
          const repo = repoOf(e.repoId);
          const issues = issuesOf(e);
          return {
            id,
            name: e.cycle.name,
            participantsCount: e.cycle.participants.length,
            defaultMode: e.cycle.report.defaultMode,
            valid: issues.length === 0,
            issues,
            repoId: e.repoId,
            stateAsOf: repo.stateAsOf,
            offline: repo.offline,
          };
        })
        .sort((a, b) => a.id.localeCompare(b.id)),
    listRepos: () => repos.map((r) => ({ ...r })),
    repoCount: () => repos.length,
    getCycle: (id) => details(entryOf(id)),
    createCycle: (rawId, rawName, repoId) => {
      const id = rawId.trim();
      const name = rawName.trim();
      if (!IDENTIFIER.test(id))
        fail(
          "invalid",
          "the project id may contain letters, digits, - and _ and must start with a letter or digit",
        );
      if (name === "" || [...name].length > 120)
        fail("invalid", "enter a name of 1 to 120 characters");
      if (entries.has(id)) fail("duplicate", `a project with the id ${id} already exists`);
      const target = repoId ? repoOf(repoId).id : DEFAULT_REPO_ID;
      const cycle = emptyCycle(id, name);
      if (isInboxCycle(id)) enforceInboxRules(cycle);
      const e: Entry = {
        repoId: target,
        cycle,
        templates: templatesOf(DEFAULT_TEMPLATE),
        topics: [],
      };
      entries.set(id, e);
      return details(e);
    },
    saveCycle: (dto) => {
      const e = entryOf(dto.id);
      const cycle = normalize(dto);
      if (isInboxCycle(cycle.id)) enforceInboxRules(cycle);
      // Like the backend: a form without a style does not wipe the stored one.
      if (dto.report.resetStyle !== true && !cycle.report.style && e.cycle.report.style)
        cycle.report.style = structuredClone(e.cycle.report.style);
      const issues = validateCycle(cycle, [...e.templates.keys()]);
      if (issues.length > 0) return { saved: false, issues, warnings: [], details: null };
      e.cycle = cycle;
      return { saved: true, issues: [], warnings: [], details: details(e) };
    },
    deleteCycle: (id) => {
      if (isInboxCycle(id))
        fail("inbox", `the ${INBOX_CYCLE_NAME} project cannot be deleted; you can rename it`);
      const e = entries.get(id);
      if (!e) return;
      entries.delete(id);
      const stillUsed = [...entries.values()].some((other) => other.repoId === e.repoId);
      if (!stillUsed) {
        const idx = repos.findIndex((r) => r.id === e.repoId);
        if (idx >= 0) repos.splice(idx, 1);
      }
    },
    listTemplates: (cycleId) => summaries(entryOf(cycleId)),
    getTemplate: (cycleId, name) => {
      const t = entryOf(cycleId).templates.get(name);
      if (!t) fail("not_found", `the template ${name} does not exist`);
      return structuredClone(t);
    },
    saveTemplate: (cycleId, t) => {
      const e = entryOf(cycleId);
      const issues = validateTemplateDto(t);
      if (issues.length > 0) return check(issues, false);
      e.templates.set(t.name, structuredClone(t));
      return check([], true);
    },
    validateTemplate: (t) => check(validateTemplateDto(t), false),
    addRepo: (req) => {
      if (req.kind === "local") {
        const path = (req.path ?? "").trim();
        if (path === "") fail("invalid", "choose the folder of the repository");
        if (/missing|nonexistent/i.test(path)) fail("invalid", "this folder does not exist");
        if (repos.some((r) => r.path.toLowerCase() === path.toLowerCase()))
          fail("duplicate", "this folder is already registered");
        const repo: RepoState = {
          id: slug(
            path,
            repos.map((r) => r.id),
            "repository",
          ),
          path,
          remote: null,
          kind: "local",
          available: true,
          stateAsOf: null,
          offline: false,
          lastError: null,
        };
        repos.push(repo);
        return { ...repo };
      }
      const url = (req.url ?? "").trim();
      if (url === "" || url.startsWith("-")) fail("invalid", "enter the address of the repository");
      const authority = /^[^:/]+:\/\/([^/?#]*)/.exec(url)?.[1] ?? "";
      if (authority.includes("@") && authority.slice(0, authority.lastIndexOf("@")).includes(":"))
        fail(
          "invalid",
          "do not put a password or token into the address; use the Git credential manager",
        );
      if (/unreachable/i.test(url))
        fail("git_failed", "git clone failed: could not resolve the host");
      const id = slug(
        url,
        repos.map((r) => r.id),
        "repository",
      );
      const repo: RepoState = {
        id,
        path: `C:\\Users\\demo\\AppData\\Roaming\\BlahBlahBot\\clones\\${id}`,
        remote: url,
        kind: "clone",
        available: true,
        stateAsOf: MOCK_TODAY,
        offline: false,
        lastError: null,
        failing: /offline/i.test(url),
      };
      repos.push(repo);
      // The repository brings a cycle of its own, named after it.
      const cycleId = id.toUpperCase().replace(/[^A-Z0-9_-]/g, "-");
      if (!entries.has(cycleId)) {
        entries.set(cycleId, {
          repoId: id,
          cycle: emptyCycle(cycleId, "Cloned project"),
          templates: templatesOf(DEFAULT_TEMPLATE),
          topics: [],
        });
      }
      return { ...repo };
    },
    pullRepo: (repoId) => {
      const repo = repoOf(repoId);
      if (repo.remote === null)
        return { repo: { ...repo }, outcome: "noRemote", error: null, warnings: [] };
      if (repo.failing) {
        repo.offline = true;
        repo.lastError = "could not resolve the host; showing the state of the last pull";
        return { repo: { ...repo }, outcome: "failed", error: repo.lastError, warnings: [] };
      }
      const outcome = repo.stateAsOf === MOCK_TODAY ? "upToDate" : "updated";
      repo.stateAsOf = MOCK_TODAY;
      repo.offline = false;
      repo.lastError = null;
      return { repo: { ...repo }, outcome, error: null, warnings: [] };
    },
    reportDefaults: (cycleId) => {
      const e = entryOf(cycleId);
      const cycle = validCycle(cycleId, "cycle_invalid").cycle;
      const types = Object.entries(cycle.report.byType).sort(([a], [b]) => a.localeCompare(b));
      return {
        cycleId: cycle.id,
        defaultMode: cycle.report.defaultMode,
        defaultTemplate: cycle.report.defaultTemplate,
        defaultMeetingType: types[0]?.[0] ?? null,
        outputLanguage: cycle.languages.output,
        detailLevel: cycle.report.detailLevel ?? "standard",
        templates: summaries(e),
        meetingTypes: types.map(([name, template]) => ({ name, template })),
        last: last && last.cycleId === cycle.id ? { ...last } : null,
      };
    },
    validateReport: (choice) => {
      const cycleId = (choice.cycleId ?? "").trim();
      if (cycleId === "") gate("choose a project before recording");
      const mode = choice.mode as string | undefined;
      if (!mode) gate("choose a report mode");
      if (!MODES.includes(mode as ReportMode)) gate(`unknown report mode "${mode}"`);
      const lang = choice.outputLanguage ?? null;
      if (lang !== null && !LANGS.includes(lang)) gate(`unknown output language "${lang}"`);
      const detailLevel = choice.detailLevel ?? null;
      if (detailLevel !== null && !DETAIL_LEVELS.includes(detailLevel))
        gate(`unknown detail level "${detailLevel}"`);
      const e = validCycle(cycleId, "report_mode_required");
      const cycle = e.cycle;
      let template = choice.template || null;
      if (template && !e.templates.has(template))
        gate(`the project has no template named "${template}"`);
      let meetingType: string | null = null;
      if (mode === "template") {
        const name = template ?? cycle.report.defaultTemplate;
        if (!e.templates.has(name)) gate(`the project has no template named "${name}"`);
        template = name;
      } else if (mode === "by-type") {
        const kind = choice.meetingType || null;
        if (!kind) gate("choose the meeting type for the by-type report");
        if (!(kind! in cycle.report.byType))
          gate(`the project does not define the meeting type "${kind}"`);
        // The meeting type picks the template.
        template = null;
        meetingType = kind;
      }
      return {
        cycleId: cycle.id,
        mode: mode as ReportMode,
        template,
        meetingType,
        outputLanguage: lang,
        detailLevel,
      };
    },
    resolveChoice: (sent, useLast) => {
      if (sent) return store.validateReport(sent);
      if (useLast && last) {
        return store.validateReport({
          cycleId: last.cycleId,
          mode: last.mode,
          template: last.template,
          meetingType: last.meetingType,
        });
      }
      return gate("choose a project and a report mode before recording");
    },
    lastReport: () => (last ? { ...last } : null),
    setLastReport: (l) => void (last = l ? { ...l } : null),
    cycle: (id) => (entries.get(id) ? structuredClone(entries.get(id)!.cycle) : null),
    template: (cycleId, name) => {
      const t = entries.get(cycleId)?.templates.get(name);
      return t ? structuredClone(t) : null;
    },
    participants: (cycleId) => structuredClone(entryOf(cycleId).cycle.participants),
    addParticipant: (cycleId, rawName) => {
      const e = entryOf(cycleId);
      const name = rawName.trim();
      const same = e.cycle.participants.find(
        (p) => p.name.trim().toLowerCase() === name.toLowerCase(),
      );
      if (same) return same.id;
      const id = slug(
        name,
        e.cycle.participants.map((p) => p.id),
        "participant",
      );
      e.cycle.participants.push({ id, name });
      return id;
    },
    renameParticipant: (cycleId, id, rawName) => {
      const e = entryOf(cycleId);
      const name = rawName.trim();
      if (
        e.cycle.participants.some(
          (p) => p.id !== id && p.name.trim().toLowerCase() === name.toLowerCase(),
        )
      )
        fail("duplicate", "a participant with this name already exists");
      const p = e.cycle.participants.find((x) => x.id === id);
      if (!p) fail("not_found", "participant not found");
      p.name = name;
    },
    removeParticipant: (cycleId, id) => {
      const e = entryOf(cycleId);
      e.cycle.participants = e.cycle.participants.filter((p) => p.id !== id);
    },
    topics: (cycleId) => structuredClone(entryOf(cycleId).topics),
    setTargetRule: (cycleId, target, mode) => {
      const e = entryOf(cycleId);
      if (mode !== null && !PUBLISH.includes(mode))
        fail("invalid", `${String(mode)} is not a publish rule`);
      // `null` removes the key: the project follows the global rule.
      const own = mode ?? undefined;
      if (target === "github") {
        if (e.cycle.targets.github || own !== undefined) {
          const github = { path: "meetings", ...e.cycle.targets.github, publish: own };
          if (own === undefined) delete github.publish;
          e.cycle.targets.github = github;
        }
      } else if (target === "discord") {
        const discord = e.cycle.targets.discord;
        if (!discord)
          fail(
            "no_target",
            "this project has no Discord target: add one in the project settings first",
          );
        else if (own === undefined) delete discord.publish;
        else discord.publish = own;
      } else if (target === "notion") {
        const notion = e.cycle.targets.notion;
        if (!notion)
          fail(
            "no_target",
            "this project has no Notion target: add one in the project settings first",
          );
        else if (own === undefined) delete notion.publish;
        else notion.publish = own;
      } else {
        fail(
          "invalid",
          `${target} is not a target with a publishing rule (github, discord or notion)`,
        );
      }
      return structuredClone(e.cycle.targets);
    },
    globalPublishRules: () => ({ ...globalRules }),
    setGlobalPublishRule: (target, mode) => {
      if (target !== "github" && target !== "discord" && target !== "notion")
        fail(
          "invalid",
          `${target} is not a target with a publishing rule (github, discord or notion)`,
        );
      if (!PUBLISH.includes(mode)) fail("invalid", `${String(mode)} is not a publish rule`);
      globalRules = { ...globalRules, [target as PublishTargetName]: mode };
      return { ...globalRules };
    },
    effectiveRules: (cycleId) => {
      const t = entryOf(cycleId).cycle.targets;
      const own: [PublishTargetName, { publish?: PublishMode } | null | undefined][] = [
        ["github", t.github ?? {}],
        ["discord", t.discord],
        ["notion", t.notion],
      ];
      return own.flatMap(([target, v]) => {
        if (!v) return [];
        const eff = resolvePublishRule(v.publish ?? null, globalRules[target]);
        return [
          {
            target,
            project: v.publish ?? null,
            global: globalRules[target],
            mode: eff.mode,
            source: eff.source,
          },
        ];
      });
    },
    setTopics: (cycleId, topics) => void (entryOf(cycleId).topics = structuredClone(topics)),
    repoOf: (cycleId) => ({ ...repoOf(entryOf(cycleId).repoId) }),
    setGithubRepo: (repoId, githubRepo, githubApi) => {
      const repo = repoOf(repoId);
      const name = (githubRepo ?? "").trim();
      const api = (githubApi ?? "").trim();
      if (name !== "" && !/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(name))
        fail("invalid", "the GitHub repository must be written owner/name");
      if (api !== "" && !/^https:\/\/[^/\s]+(\/[^\s]*)?$/.test(api))
        fail("invalid", "the API address must start with https://");
      repo.githubRepo = name === "" ? null : name;
      repo.githubApi = api === "" ? null : api.replace(/\/+$/, "");
      return { ...repo };
    },
  };
  return store;
}
