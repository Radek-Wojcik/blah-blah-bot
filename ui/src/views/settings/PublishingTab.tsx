import { useEffect, useId, useState } from "react";
import { useBackend } from "../../backend-context";
import { HelpPopover } from "../../components/HelpPopover";
import { errorMessage, useCycles } from "../../hooks";
import type {
  CycleListItem,
  CycleRepoView,
  CycleTargets,
  EffectivePublishRule,
  GlobalPublishRules,
  PublishMode,
  PublishTargetName,
  PublishingSecrets,
} from "../../ipc/types";
import {
  DEFAULT_GLOBAL_RULES,
  STATUS_WRITE_BACK_NOTE,
  UNCONFIGURED_TARGET_HINT,
  isDiscordConfigured,
} from "../../publish";
import { RuleChoice } from "../RuleChoice";

function ProjectPublishRules({
  cycle,
  repo,
  reposLoaded,
  version,
  globalVersion,
}: {
  cycle: CycleListItem;
  repo?: CycleRepoView;
  reposLoaded: boolean;
  version: unknown;
  /** Changes when a global rule changes, so the effective rules are read again. */
  globalVersion: unknown;
}) {
  const backend = useBackend();
  const [targets, setTargets] = useState<CycleTargets | null>(null);
  /** The rule in force per target and where it comes from, resolved by the backend. */
  const [effective, setEffective] = useState<EffectivePublishRule[] | null>(null);
  const [secrets, setSecrets] = useState<PublishingSecrets | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  /** Bumped after a change: the one effect below reads again, and drops answers that are late. */
  const [reloadKey, setReloadKey] = useState(0);

  useEffect(() => {
    let cancelled = false;
    // The targets and the stored secrets arrive together, so a switch never shows a
    // configured target as unconfigured for a moment.
    Promise.all([
      backend.getCycle(cycle.id),
      backend.publishingSecrets().catch(() => null),
      backend.effectivePublishRules(cycle.id),
    ])
      .then(([d, sec, rules]) => {
        if (cancelled) return;
        setSecrets(sec);
        setTargets(d.cycle.targets);
        setEffective(rules);
      })
      .catch((e) => {
        if (!cancelled) setError(errorMessage(e));
      });
    return () => {
      cancelled = true;
    };
  }, [backend, cycle.id, version, globalVersion, reloadKey]);

  /** `null` removes the project's own rule: it uses the global setting again. */
  const change = (target: PublishTargetName, mode: PublishMode | null) => {
    setError(null);
    setBusy(true);
    backend
      .setTargetRule(cycle.id, target, mode)
      .then(() => setReloadKey((k) => k + 1))
      .catch((e) => setError(errorMessage(e)))
      .finally(() => setBusy(false));
  };

  if (!targets || !effective) return error ? <p className="error">{error}</p> : null;
  const ruleOf = (target: PublishTargetName) => effective.find((r) => r.target === target) ?? null;
  const github = ruleOf("github");
  const discord = ruleOf("discord");
  const notion = ruleOf("notion");
  const inheritOf = (rule: EffectivePublishRule, target: PublishTargetName) => ({
    global: rule.global,
    source: rule.source,
    onInherit: () => change(target, null),
  });
  const githubConfigured = Boolean(repo?.remote || repo?.githubRepo);
  const webhookRef = targets.discord?.webhook?.trim() ?? "";
  const webhookSet = Boolean(secrets?.targets.find((t) => t.reference === webhookRef)?.set);
  const discordConfigured = isDiscordConfigured(targets.discord, webhookSet);
  const notionConfigured = Boolean(targets.notion?.database?.trim());

  return (
    <div className="panel quiet">
      <div className="panel-body">
        <p className="token-state">
          {cycle.name} <span className="person-meta">{cycle.id}</span>
        </p>
        <div className="rule-row">
          <span className="field-label">GitHub</span>
          <RuleChoice
            name={`GitHub, project ${cycle.name}`}
            target="github"
            value={github?.mode ?? DEFAULT_GLOBAL_RULES.github}
            inherit={github ? inheritOf(github, "github") : undefined}
            disabled={busy || !reposLoaded}
            disabledReason={
              !reposLoaded || githubConfigured ? undefined : UNCONFIGURED_TARGET_HINT.github
            }
            onChange={(m) => change("github", m)}
          />
        </div>
        {discord !== null ? (
          <div className="rule-row">
            <span className="field-label">Discord</span>
            <RuleChoice
              name={`Discord, project ${cycle.name}`}
              target="discord"
              value={discord.mode}
              inherit={inheritOf(discord, "discord")}
              disabled={busy}
              disabledReason={discordConfigured ? undefined : UNCONFIGURED_TARGET_HINT.discord}
              onChange={(m) => change("discord", m)}
            />
          </div>
        ) : (
          <p className="target-rule-help">
            No Discord target on this project. Configure Discord inside Project Settings if needed.
          </p>
        )}
        {notion !== null ? (
          <div className="rule-row">
            <span className="field-label">Notion</span>
            <RuleChoice
              name={`Notion, project ${cycle.name}`}
              target="notion"
              value={notion.mode}
              inherit={inheritOf(notion, "notion")}
              disabled={busy}
              disabledReason={notionConfigured ? undefined : UNCONFIGURED_TARGET_HINT.notion}
              onChange={(m) => change("notion", m)}
            />
          </div>
        ) : (
          <p className="target-rule-help">
            No Notion target on this project. Configure Notion inside Project Settings if needed.
          </p>
        )}
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
      </div>
    </div>
  );
}

/**
 * The global "When to publish" rules: what each target does in every project that has no rule of
 * its own. A change is saved at once and tells the project list below to read its rules again.
 */
function GlobalPublishRulesEditor({ onChanged }: { onChanged: () => void }) {
  const backend = useBackend();
  const [rules, setRules] = useState<GlobalPublishRules | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let cancelled = false;
    backend
      .getSettings()
      .then((s) => {
        if (!cancelled) setRules(s.publishRules ?? DEFAULT_GLOBAL_RULES);
      })
      .catch((e) => {
        if (!cancelled) setError(errorMessage(e));
      });
    return () => {
      cancelled = true;
    };
  }, [backend]);

  const change = (target: PublishTargetName, mode: PublishMode) => {
    setError(null);
    setBusy(true);
    backend
      .setGlobalPublishRule(target, mode)
      .then((next) => {
        setRules(next);
        onChanged();
      })
      .catch((e) => setError(errorMessage(e)))
      .finally(() => setBusy(false));
  };

  if (!rules) return error ? <p className="error">{error}</p> : null;
  const rows: [PublishTargetName, string][] = [
    ["github", "GitHub"],
    ["discord", "Discord"],
    ["notion", "Notion"],
  ];
  return (
    <div className="panel quiet">
      <div className="panel-body">
        <p className="token-state">Default for all projects</p>
        {rows.map(([target, label]) => (
          <div className="rule-row" key={target}>
            <span className="field-label">{label}</span>
            <RuleChoice
              name={`${label}, all projects`}
              target={target}
              value={rules[target]}
              disabled={busy}
              onChange={(m) => change(target, m)}
            />
          </div>
        ))}
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
      </div>
    </div>
  );
}

/**
 * Settings > When to publish: global publishing rules (always visible) and a collapsible
 * per-project override list (collapsed by default).
 */
export function PublishingTab() {
  const { cycles, repos, reposLoaded } = useCycles();
  /** Bumped when a global publish rule changes, so each project reads its effective rules again. */
  const [globalRulesVersion, setGlobalRulesVersion] = useState(0);
  const [projectsOpen, setProjectsOpen] = useState(false);
  const projectsListId = useId();
  const validCycles = (cycles ?? []).filter((c) => c.valid);

  return (
    <div className="settings-pane">
      <section aria-labelledby="publish-defaults-heading">
        <div className="field-label-row">
          <h3 id="publish-defaults-heading" className="sub-head">
            When to publish
          </h3>
          <HelpPopover
            title="When to publish"
            recommended="On approval so you can review notes and tasks before sharing"
          >
            <p>
              <strong>Off:</strong> Never publishes to that target.
            </p>
            <p>
              <strong>On approval:</strong> Waits until you review the draft and click Publish.
            </p>
            <p>
              <strong>Automatic:</strong> Publishes right after processing finishes.
            </p>
          </HelpPopover>
        </div>
        <p className="section-hint">
          Choose here whether publishing to each target is Off, On approval, or Automatic. This is
          the default for every project; a project can override it below or in its project settings,
          and a project set to "Use global setting" follows what you choose here.{" "}
          {STATUS_WRITE_BACK_NOTE}
        </p>
        <GlobalPublishRulesEditor onChanged={() => setGlobalRulesVersion((v) => v + 1)} />

        <div className="collapsible-section">
          <h4 className="collapsible-heading">
            <button
              type="button"
              className="collapsible-toggle"
              aria-expanded={projectsOpen}
              aria-controls={projectsOpen ? projectsListId : undefined}
              onClick={() => setProjectsOpen((open) => !open)}
            >
              <span className="collapsible-chevron" aria-hidden="true">
                {projectsOpen ? "▾" : "▸"}
              </span>
              <span>Per-project publishing rules ({validCycles.length})</span>
            </button>
          </h4>
          {projectsOpen && (
            <div id={projectsListId} className="collapsible-body">
              {validCycles.length === 0 ? (
                <p className="empty">No usable projects yet. Create one on the Projects page.</p>
              ) : (
                <div className="secret-list">
                  {validCycles.map((c) => (
                    <ProjectPublishRules
                      key={c.id}
                      cycle={c}
                      repo={repos.find((r) => r.id === c.repoId)}
                      reposLoaded={reposLoaded}
                      version={cycles}
                      globalVersion={globalRulesVersion}
                    />
                  ))}
                </div>
              )}
            </div>
          )}
        </div>
      </section>
    </div>
  );
}
