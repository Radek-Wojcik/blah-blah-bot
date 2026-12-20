import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useBackend } from "../backend-context";
import { BrowseButton } from "../components/BrowseButton";
import { HelpPopover } from "../components/HelpPopover";
import { errorMessage } from "../hooks";
import { notifySettingsChanged } from "../hotkeys";
import { bytesToBlob } from "../ipc/bytes";
import type { CycleListItem, GlobalVoiceProfile, VoiceTrimReport } from "../ipc/types";
import type { EditableTabProps } from "./Settings";

type Confirm =
  | { kind: "delete"; profile: GlobalVoiceProfile }
  | { kind: "all" }
  | { kind: "trim"; limit: number; report: VoiceTrimReport };
type SortMode = "name" | "project";

const MAX_VISIBLE_PROJECT_TAGS = 3;
const DEFAULT_VOICE_SAMPLES_PER_PERSON = 5;
const VOICE_SAMPLE_LIMIT_OPTIONS = [3, 4, 5] as const;
const EMPTY_PROJECT_META: { availableProjects: CycleListItem[]; orderedProjects: string[] } = {
  availableProjects: [],
  orderedProjects: [],
};

function normalizeSampleLimit(value: number | undefined): number {
  return value === 3 || value === 4 || value === 5 ? value : DEFAULT_VOICE_SAMPLES_PER_PERSON;
}

function useSampleClipPlayer(onError: (msg: string) => void) {
  const backend = useBackend();
  const [playingId, setPlayingId] = useState<string | null>(null);
  const activeRef = useRef<{ audio: HTMLAudioElement; url: string } | null>(null);
  const tokenRef = useRef(0);

  const stop = useCallback(() => {
    tokenRef.current += 1;
    const current = activeRef.current;
    activeRef.current = null;
    if (current) {
      current.audio.pause();
      URL.revokeObjectURL(current.url);
    }
    setPlayingId(null);
  }, []);

  const toggle = useCallback(
    async (profileId: string) => {
      const wasPlaying = playingId === profileId;
      stop();
      if (wasPlaying) return;
      const mine = tokenRef.current;
      setPlayingId(profileId);
      let reported = false;
      const reportError = (msg: string) => {
        if (reported) return;
        reported = true;
        onError(msg);
      };
      try {
        const bytes = await backend.voiceProfileSampleClip(profileId);
        if (tokenRef.current !== mine) return;
        const blob = bytesToBlob(bytes, "audio/wav");
        const url = URL.createObjectURL(blob);
        if (tokenRef.current !== mine) {
          URL.revokeObjectURL(url);
          return;
        }
        const audio = new Audio(url);
        activeRef.current = { audio, url };
        audio.onended = () => {
          if (tokenRef.current === mine) stop();
        };
        audio.onerror = () => {
          if (tokenRef.current === mine) {
            stop();
            reportError("Sample clip could not be played.");
          }
        };
        await Promise.resolve(audio.play());
      } catch (e) {
        if (tokenRef.current === mine) {
          stop();
          reportError(`Sample clip could not be played: ${errorMessage(e)}`);
        }
      }
    },
    [backend, onError, playingId, stop],
  );

  useEffect(() => stop, [stop]);
  return { playingId, toggle, stop };
}

/**
 * Participants and their voice profiles across projects:
 * project badges, playable sample clip, manual 15-30 s enrollment, rename, and delete.
 */
export function VoiceProfiles({ onDirtyChange, registerHandle }: Partial<EditableTabProps> = {}) {
  const backend = useBackend();
  const [profiles, setProfiles] = useState<GlobalVoiceProfile[] | null>(null);
  const [cycles, setCycles] = useState<CycleListItem[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [ownerBusy, setOwnerBusy] = useState(false);
  const [sampleLimit, setSampleLimit] = useState<number>(DEFAULT_VOICE_SAMPLES_PER_PERSON);
  const [sampleLimitBusy, setSampleLimitBusy] = useState(false);
  const [trimMessage, setTrimMessage] = useState<string | null>(null);
  const [trimPreview, setTrimPreview] = useState<VoiceTrimReport | null>(null);
  const [renaming, setRenaming] = useState<{ id: string; name: string } | null>(null);
  const [confirm, setConfirm] = useState<Confirm | null>(null);
  const [sortBy, setSortBy] = useState<SortMode>("name");
  const [expandedTags, setExpandedTags] = useState<Set<string>>(() => new Set());
  const [projectMenu, setProjectMenu] = useState<{
    profileId: string;
    profileName: string;
    projects: CycleListItem[];
    top: number;
    left: number;
  } | null>(null);

  const [enrollName, setEnrollName] = useState("");
  const [enrollCycleId, setEnrollCycleId] = useState("");
  const [enrollPath, setEnrollPath] = useState("");
  const [enrolling, setEnrolling] = useState(false);
  const [enrollStatus, setEnrollStatus] = useState<string | null>(null);

  const player = useSampleClipPlayer(setError);

  // Only the newest preview request may update the "Trim now" state.
  const trimPreviewSeq = useRef(0);
  const refreshTrimPreview = useCallback(
    async (limit: number) => {
      const seq = ++trimPreviewSeq.current;
      let report: VoiceTrimReport | null;
      try {
        report = await backend.previewVoiceTrim(limit);
      } catch {
        report = null;
      }
      if (seq === trimPreviewSeq.current) setTrimPreview(report);
    },
    [backend],
  );

  const load = useCallback(() => {
    void Promise.all([
      backend.listAllVoiceProfiles(),
      backend.listCycles(),
      backend.getSettings().catch(() => null),
    ])
      .then(([allProfiles, allCycles, settings]) => {
        setProfiles(allProfiles);
        setCycles(allCycles);
        const nextLimit = settings
          ? normalizeSampleLimit(settings.voiceSamplesPerPerson)
          : DEFAULT_VOICE_SAMPLES_PER_PERSON;
        if (settings) {
          setSampleLimit(nextLimit);
        }
        void refreshTrimPreview(nextLimit);
      })
      .catch((e) => setError(errorMessage(e)));
  }, [backend, refreshTrimPreview]);

  const updateSampleLimit = useCallback(
    async (next: number) => {
      const prev = sampleLimit;
      setSampleLimit(next);
      setSampleLimitBusy(true);
      setError(null);
      try {
        // Only this one key is written: a full settings save here could overwrite other
        // changes (and a stale preferences form cannot overwrite this one).
        await backend.setVoiceSamplesPerPerson(next);
        notifySettingsChanged();
        await refreshTrimPreview(next);
      } catch (e) {
        setSampleLimit(prev);
        setError(errorMessage(e));
      } finally {
        setSampleLimitBusy(false);
      }
    },
    [backend, sampleLimit, refreshTrimPreview],
  );

  useEffect(() => {
    load();
    let off: (() => void) | undefined;
    let cancelled = false;
    void backend.onCyclesChanged(load).then((u) => {
      if (cancelled) u();
      else off = u;
    });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend, load]);

  const act = (p: Promise<unknown>) => {
    setError(null);
    return p.then(load).catch((e) => setError(errorMessage(e)));
  };

  useEffect(() => {
    if (confirm === null) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setConfirm(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [confirm]);

  useEffect(() => {
    if (!projectMenu) return;
    const onDown = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (
        target?.closest("[data-project-menu-portal]") ||
        target?.closest("[data-add-project-btn]")
      ) {
        return;
      }
      setProjectMenu(null);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setProjectMenu(null);
    };
    const onScroll = () => setProjectMenu(null);
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", onScroll);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onScroll);
    };
  }, [projectMenu]);

  const askTrim = async () => {
    setError(null);
    setTrimMessage(null);
    try {
      const report = await backend.previewVoiceTrim(sampleLimit);
      if (report.samples === 0) {
        setTrimMessage(`Nothing to trim: nobody has more than ${sampleLimit} automatic samples.`);
        return;
      }
      setConfirm({ kind: "trim", limit: sampleLimit, report });
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  const runConfirm = () => {
    if (confirm === null) return;
    const c = confirm;
    setConfirm(null);
    player.stop();
    if (c.kind === "delete") void act(backend.deleteParticipant(c.profile.id));
    else if (c.kind === "trim") {
      void act(
        backend.trimVoiceSamples(c.limit).then((done) => {
          setTrimMessage(
            `Removed ${done.samples} voice samples and ${done.clips} clip recordings.`,
          );
        }),
      );
    } else void act(backend.deleteVoiceData());
  };

  const enroll = useCallback(async (): Promise<boolean> => {
    if (enrollName.trim() === "" || enrollPath.trim() === "") return false;
    setError(null);
    setEnrollStatus(null);
    setEnrolling(true);
    try {
      const created = await backend.enrollVoiceProfile(
        enrollName.trim(),
        enrollCycleId === "" ? null : enrollCycleId,
        enrollPath.trim(),
      );
      setProfiles((cur) => {
        const base = (cur ?? []).filter((item) => item.id !== created.id);
        return [...base, created].sort((a, b) => a.name.localeCompare(b.name));
      });
      setEnrollName("");
      setEnrollPath("");
      setEnrollStatus(`Enrolled voice profile for ${created.name}.`);
      load();
      return true;
    } catch (err) {
      setError(errorMessage(err));
      return false;
    } finally {
      setEnrolling(false);
    }
  }, [backend, enrollCycleId, enrollName, enrollPath, load]);

  const handleEnroll = (e: React.FormEvent) => {
    e.preventDefault();
    void enroll();
  };

  const enrollDirty = enrollName.trim() !== "" || enrollPath.trim() !== "";
  const renameDirty =
    renaming !== null &&
    profiles?.find((p) => p.id === renaming.id)?.name.trim() !== renaming.name.trim();
  const dirty = enrollDirty || renameDirty;

  const save = useCallback(async (): Promise<boolean> => {
    if (enrollDirty) {
      if (enrollName.trim() === "" || enrollPath.trim() === "") {
        setError("Enter both a person name and a sample path to enroll, or discard the entry.");
        return false;
      }
      if (!(await enroll())) return false;
    }
    if (renameDirty && renaming) {
      if (renaming.name.trim() === "") {
        setError("A voice profile needs a name.");
        return false;
      }
      try {
        await backend.renameParticipant(renaming.id, renaming.name);
        setRenaming(null);
        load();
      } catch (err) {
        setError(errorMessage(err));
        return false;
      }
    }
    return true;
  }, [backend, enroll, enrollDirty, enrollName, enrollPath, load, renameDirty, renaming]);

  const discard = useCallback(() => {
    setEnrollName("");
    setEnrollPath("");
    setEnrollStatus(null);
    setRenaming(null);
    setError(null);
  }, []);

  useEffect(() => {
    onDirtyChange?.(dirty);
  }, [dirty, onDirtyChange]);

  useEffect(() => () => onDirtyChange?.(false), [onDirtyChange]);

  useEffect(() => {
    registerHandle?.({ save, discard });
    return () => registerHandle?.(null);
  }, [registerHandle, save, discard]);

  const projectNameById = useMemo(() => new Map(cycles.map((c) => [c.id, c.name])), [cycles]);

  const projectLabel = useCallback(
    (projectId: string) => projectNameById.get(projectId) ?? "Unknown project",
    [projectNameById],
  );

  const sortedProfiles = useMemo(() => {
    const list = [...(profiles ?? [])];
    list.sort((a, b) => {
      if (sortBy === "project") {
        const aHasProjects = a.projects.length > 0;
        const bHasProjects = b.projects.length > 0;
        if (aHasProjects !== bHasProjects) return aHasProjects ? -1 : 1;
        if (aHasProjects && bHasProjects) {
          const aNames = a.projects
            .map(projectLabel)
            .sort((x, y) => x.localeCompare(y, undefined, { sensitivity: "base" }));
          const bNames = b.projects
            .map(projectLabel)
            .sort((x, y) => x.localeCompare(y, undefined, { sensitivity: "base" }));
          const byProj = aNames[0].localeCompare(bNames[0], undefined, { sensitivity: "base" });
          if (byProj !== 0) return byProj;
        }
      }
      const byName = a.name.localeCompare(b.name, undefined, { sensitivity: "base" });
      return byName !== 0 ? byName : a.id.localeCompare(b.id);
    });
    return list;
  }, [profiles, projectLabel, sortBy]);

  const nameCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const p of sortedProfiles) {
      const key = p.name.trim().toLowerCase();
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    return counts;
  }, [sortedProfiles]);

  const validCycles = useMemo(() => cycles.filter((c) => c.valid), [cycles]);

  const profileProjectMeta = useMemo(() => {
    const map = new Map<
      string,
      { availableProjects: CycleListItem[]; orderedProjects: string[] }
    >();
    for (const p of sortedProfiles) {
      const assigned = new Set(p.projects);
      const availableProjects = validCycles.filter((c) => !assigned.has(c.id));
      const orderedProjects = [...p.projects].sort((a, b) =>
        projectLabel(a).localeCompare(projectLabel(b), undefined, { sensitivity: "base" }),
      );
      map.set(p.id, { availableProjects, orderedProjects });
    }
    return map;
  }, [sortedProfiles, validCycles, projectLabel]);

  const openProjectMenu = (
    e: React.MouseEvent<HTMLButtonElement>,
    profile: GlobalVoiceProfile,
    available: CycleListItem[],
  ) => {
    if (projectMenu?.profileId === profile.id) {
      setProjectMenu(null);
      return;
    }
    const rect = e.currentTarget.getBoundingClientRect();
    const menuWidth = 240;
    const menuHeight = 220;
    const left = Math.max(8, Math.min(rect.left, window.innerWidth - menuWidth - 8));
    const top = Math.max(8, Math.min(rect.bottom + 4, window.innerHeight - menuHeight - 8));
    setProjectMenu({
      profileId: profile.id,
      profileName: profile.name,
      projects: available,
      top,
      left,
    });
  };

  return (
    <div className="settings-pane">
      <div className="panel quiet">
        <div className="panel-body">
          <div className="field-label-row" style={{ marginBottom: 8 }}>
            <h3 className="sub-head" style={{ margin: 0 }}>
              Add voice profile manually
            </h3>
            <HelpPopover
              title="Manual Voice Enrollment"
              recommended="15–30 seconds of clean solo speech (.wav, .mp3, or .mp4)"
            >
              <p>
                A clean 15–30 s solo speech clip lets the app recognize this speaker automatically
                across future meetings and projects.
              </p>
              <p>
                Choose <strong>All projects (Global)</strong> or link the profile to a specific
                project.
              </p>
            </HelpPopover>
          </div>

          <form
            className="form"
            aria-label="Add voice profile manually"
            onSubmit={(e) => void handleEnroll(e)}
          >
            <div className="settings-grid-2col">
              <label>
                Person name
                <input
                  aria-label="Person name"
                  value={enrollName}
                  maxLength={80}
                  placeholder="Alex Kowalski"
                  onChange={(e) => setEnrollName(e.target.value)}
                />
              </label>
              <label>
                Project
                <select
                  aria-label="Project"
                  value={enrollCycleId}
                  onChange={(e) => setEnrollCycleId(e.target.value)}
                >
                  <option value="">All projects (Global)</option>
                  {cycles.map((c) => (
                    <option key={c.id} value={c.id}>
                      {c.name}
                    </option>
                  ))}
                </select>
              </label>
            </div>
            <label>
              15–30 s audio/video sample path
              <span className="path-row">
                <input
                  aria-label="15–30 s audio/video sample path"
                  value={enrollPath}
                  placeholder="C:\Audio\alex-sample-20s.wav"
                  onChange={(e) => setEnrollPath(e.target.value)}
                />
                <BrowseButton
                  target={{ file: "audio" }}
                  label="Browse for the voice sample"
                  title="Choose a voice sample"
                  onPicked={setEnrollPath}
                />
              </span>
              <small>Provide a 15–30 second recording where only this person speaks clearly.</small>
            </label>
            <p className="person-meta" data-testid="enroll-hint">
              {enrollDirty
                ? "Not enrolled yet: press Enroll voice profile, or it counts as an unsaved change."
                : "Enrolling saves immediately; nothing else to save here."}
            </p>
            {enrollStatus && (
              <p className="secret-result" role="status">
                {enrollStatus}
              </p>
            )}
            <div className="actions">
              <button
                type="submit"
                className="btn"
                disabled={enrolling || enrollName.trim() === "" || enrollPath.trim() === ""}
              >
                {enrolling ? "Enrolling…" : "Enroll voice profile"}
              </button>
            </div>
          </form>
        </div>
      </div>

      <div className="panel quiet">
        <div className="panel-body">
          <div className="people-header">
            <h3 className="sub-head" style={{ margin: 0 }}>
              Voice profiles
            </h3>
            <label className="people-sort">
              <span>Sort by</span>
              <select
                aria-label="Sort voice profiles"
                value={sortBy}
                onChange={(e) => setSortBy(e.target.value as SortMode)}
              >
                <option value="name">Name</option>
                <option value="project">Project</option>
              </select>
            </label>
          </div>
          <p className="notice">
            A profile is a numeric fingerprint of a voice, learned from confirmed meeting speakers
            or manual samples. It stays on this computer and recognizes the person across meetings.
          </p>
          <div className="voice-sample-limit">
            <label className="voice-sample-limit-row">
              <span>Voice samples per person</span>
              <select
                aria-label="Voice samples per person"
                value={sampleLimit}
                disabled={sampleLimitBusy}
                onChange={(e) => void updateSampleLimit(Number(e.target.value))}
              >
                {VOICE_SAMPLE_LIMIT_OPTIONS.map((opt) => (
                  <option key={opt} value={opt}>
                    {opt} samples
                  </option>
                ))}
              </select>
            </label>
            <p className="person-meta">
              At most this many voice samples are kept per person. Manually enrolled samples count
              toward the limit but are never removed; surplus automatic samples are trimmed
              automatically when a new sample is added, keeping the strongest and most recent ones.
            </p>
            {trimPreview && trimPreview.samples > 0 && (
              <div className="actions">
                <button
                  type="button"
                  className="btn btn-small btn-ghost"
                  disabled={sampleLimitBusy}
                  onClick={() => void askTrim()}
                >
                  Trim now
                </button>
              </div>
            )}
            {trimMessage && (
              <p className="person-meta" role="status">
                {trimMessage}
              </p>
            )}
          </div>
          {error && (
            <p className="error" role="alert">
              {error}
            </p>
          )}
          {profiles && profiles.length === 0 && (
            <p className="empty">
              No voice profiles yet. Enroll a 15–30 s sample above or confirm voices in a processed
              meeting.
            </p>
          )}
          <ul className="people" aria-label="Voice profiles">
            {sortedProfiles.map((p) => {
              const isPlaying = player.playingId === p.id;
              const isDuplicateName = (nameCounts.get(p.name.trim().toLowerCase()) ?? 0) > 1;
              const { availableProjects, orderedProjects } =
                profileProjectMeta.get(p.id) ?? EMPTY_PROJECT_META;
              const isExpanded = expandedTags.has(p.id);
              const visibleProjects =
                isExpanded || orderedProjects.length <= MAX_VISIBLE_PROJECT_TAGS
                  ? orderedProjects
                  : orderedProjects.slice(0, MAX_VISIBLE_PROJECT_TAGS);
              const hiddenProjects =
                isExpanded || orderedProjects.length <= MAX_VISIBLE_PROJECT_TAGS
                  ? []
                  : orderedProjects.slice(MAX_VISIBLE_PROJECT_TAGS);
              return (
                <li key={p.id} className="person">
                  {renaming?.id === p.id ? (
                    <form
                      className="person-rename"
                      onSubmit={(e) => {
                        e.preventDefault();
                        const name = renaming.name;
                        void act(backend.renameParticipant(p.id, name)).then(() =>
                          setRenaming((cur) => (cur?.id === p.id ? null : cur)),
                        );
                      }}
                    >
                      <input
                        className="voice-input"
                        aria-label={`New name for ${p.name}`}
                        maxLength={80}
                        autoFocus
                        value={renaming.name}
                        onChange={(e) => setRenaming({ id: p.id, name: e.target.value })}
                        onKeyDown={(e) => {
                          if (e.key === "Escape") {
                            e.stopPropagation();
                            setRenaming(null);
                          }
                        }}
                      />
                      <button
                        className="btn btn-small"
                        type="submit"
                        disabled={renaming.name.trim() === ""}
                      >
                        Save
                      </button>
                      <button
                        className="btn btn-small btn-ghost"
                        type="button"
                        onClick={() => setRenaming(null)}
                      >
                        Cancel
                      </button>
                    </form>
                  ) : (
                    <>
                      <div className="person-main">
                        <div className="person-name-row">
                          <span className="person-name">{p.name}</span>
                          {p.isOwner && <span className="badge badge-ok">Owner</span>}
                          <div className="person-tags">
                            {orderedProjects.length > 0 ? (
                              <>
                                {visibleProjects.map((proj) => {
                                  const label = projectLabel(proj);
                                  return (
                                    <span key={proj} className="badge badge-recovered person-tag">
                                      <span>{label}</span>
                                      <button
                                        type="button"
                                        className="btn btn-small btn-ghost person-tag-remove"
                                        aria-label={`Remove ${label} from ${p.name}`}
                                        onClick={() =>
                                          void act(backend.removeProfileFromProject(p.id, proj))
                                        }
                                      >
                                        ×
                                      </button>
                                    </span>
                                  );
                                })}
                                {hiddenProjects.length > 0 && (
                                  <button
                                    type="button"
                                    className="badge person-tag-more"
                                    title={hiddenProjects.map(projectLabel).join(", ")}
                                    aria-label={`Show ${hiddenProjects.length} more projects for ${p.name}`}
                                    onClick={() =>
                                      setExpandedTags((cur) => {
                                        const next = new Set(cur);
                                        next.add(p.id);
                                        return next;
                                      })
                                    }
                                  >
                                    +{hiddenProjects.length}
                                  </button>
                                )}
                              </>
                            ) : (
                              <span className="badge">Global</span>
                            )}
                            {availableProjects.length > 0 && (
                              <button
                                type="button"
                                data-add-project-btn
                                className="btn btn-small btn-ghost person-add-project"
                                aria-label={`Add ${p.name} to project`}
                                aria-expanded={projectMenu?.profileId === p.id}
                                title="Add to project"
                                onClick={(e) => openProjectMenu(e, p, availableProjects)}
                              >
                                +
                              </button>
                            )}
                            {isDuplicateName && (
                              <span className="badge">Possible duplicate name</span>
                            )}
                          </div>
                        </div>
                        <div className="person-meta-row">
                          <span className="person-meta">
                            {p.sampleCount === 0
                              ? "No voice learned yet"
                              : `${p.sampleCount} ${p.sampleCount === 1 ? "sample" : "samples"}`}
                          </span>
                          <label
                            className="person-owner-toggle"
                            title="Used for first-person tasks when no speaker is recognized"
                          >
                            <input
                              type="checkbox"
                              checked={Boolean(p.isOwner)}
                              disabled={ownerBusy}
                              aria-label={`This is me (owner): ${p.name}`}
                              onChange={(e) => {
                                const nextId = e.target.checked ? p.id : null;
                                setOwnerBusy(true);
                                void act(backend.setOwnerVoiceProfile(nextId)).finally(() =>
                                  setOwnerBusy(false),
                                );
                              }}
                            />
                            <span>This is me (owner)</span>
                          </label>
                        </div>
                      </div>
                      <div className="person-actions">
                        {p.hasSampleClip ? (
                          <button
                            type="button"
                            className={
                              isPlaying
                                ? "btn btn-small btn-stop person-action-btn"
                                : "btn btn-small person-action-btn"
                            }
                            aria-label={
                              isPlaying ? `Stop sample for ${p.name}` : `Play sample for ${p.name}`
                            }
                            onClick={() => void player.toggle(p.id)}
                          >
                            {isPlaying ? "Stop" : "Play sample"}
                          </button>
                        ) : (
                          <span aria-hidden="true" />
                        )}
                        <button
                          type="button"
                          className="btn btn-small btn-ghost person-action-btn"
                          aria-label={`Rename ${p.name}`}
                          onClick={() => setRenaming({ id: p.id, name: p.name })}
                        >
                          Rename
                        </button>
                        <button
                          type="button"
                          className="btn btn-small btn-record person-action-btn"
                          aria-label={`Delete ${p.name}`}
                          onClick={() => setConfirm({ kind: "delete", profile: p })}
                        >
                          Delete participant
                        </button>
                      </div>
                    </>
                  )}
                </li>
              );
            })}
          </ul>
          <div className="actions">
            <button
              type="button"
              className="btn btn-record"
              onClick={() => setConfirm({ kind: "all" })}
            >
              Delete all voice data
            </button>
          </div>
        </div>
      </div>

      {projectMenu &&
        createPortal(
          <div
            data-project-menu-portal
            className="person-project-menu"
            role="menu"
            aria-label={`Add ${projectMenu.profileName} to project`}
            style={{ top: projectMenu.top, left: projectMenu.left }}
          >
            {projectMenu.projects.map((c) => (
              <button
                key={c.id}
                type="button"
                role="menuitem"
                className="person-project-menu-item"
                onClick={() => {
                  const pid = projectMenu.profileId;
                  setProjectMenu(null);
                  void act(backend.addProfileToProject(pid, c.id));
                }}
              >
                {c.name}
              </button>
            ))}
          </div>,
          document.body,
        )}

      {confirm && (
        <div className="modal-backdrop">
          <div
            className="panel modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="voice-confirm-title"
          >
            <div className="panel-body">
              <h3 id="voice-confirm-title" className="modal-title">
                {confirm.kind === "delete" && "Delete this participant?"}
                {confirm.kind === "all" && "Delete all voice data?"}
                {confirm.kind === "trim" && "Trim voice samples now?"}
              </h3>
              <p className="modal-text">
                {confirm.kind === "delete" &&
                  `${confirm.profile.name} and their voice profile are deleted. Voices in meetings that were named after them become unnamed. This cannot be undone.`}
                {confirm.kind === "all" &&
                  "This removes all voice profiles, all stored voice embeddings of your meetings and all sample clips. Participant names are kept, but nobody is recognized automatically until you name voices again. This cannot be undone."}
                {confirm.kind === "trim" &&
                  `This permanently removes ${confirm.report.samples} automatic voice samples and ${confirm.report.clips} clip recordings so that nobody keeps more than ${confirm.limit} samples. Manually enrolled samples are never removed. This cannot be undone.`}
              </p>
              {confirm.kind === "trim" && (
                <ul className="modal-text" aria-label="People affected">
                  {confirm.report.people.map((p) => (
                    <li key={p.id}>
                      {p.name}: {p.samples} samples, {p.clips} clips
                    </li>
                  ))}
                </ul>
              )}
              <div className="actions">
                <button
                  type="button"
                  className="btn btn-ghost"
                  autoFocus
                  onClick={() => setConfirm(null)}
                >
                  Cancel
                </button>
                <button type="button" className="btn btn-record" onClick={runConfirm}>
                  {confirm.kind === "delete" && "Delete participant"}
                  {confirm.kind === "all" && "Delete all voice data"}
                  {confirm.kind === "trim" && "Remove samples"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
