import { useCallback, useEffect, useRef, useState } from "react";
import { useBackend } from "./backend-context";
import { isIpcError } from "./ipc/tauri";
import type {
  CycleListItem,
  CycleRepoView,
  CycleTasks,
  JobState,
  MeetingSummary,
  OutboxState,
  QueueState,
  RecordingLevels,
  RecordingState,
  SourceInfo,
  Topic,
} from "./ipc/types";

const IDLE_BARS: number[] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

const idleLevels: RecordingLevels = {
  peak: 0,
  rms: 0,
  bars: IDLE_BARS,
  peakHold: 0,
};

const idle: RecordingState = {
  status: "idle",
  meetingId: null,
  elapsedMs: 0,
  sources: [],
  screenshotCount: 0,
};

export function errorMessage(e: unknown): string {
  if (isIpcError(e)) return e.message;
  if (e instanceof Error) return e.message;
  return String(e);
}

/** Live recording state: loaded once, then replaced by every `recording-state` event. */
export function useRecordingState(): RecordingState {
  const backend = useBackend();
  const [state, setState] = useState<RecordingState>(idle);
  useEffect(() => {
    let off: (() => void) | undefined;
    let cancelled = false;
    void backend.recordingState().then((s) => !cancelled && setState(s));
    void backend.onRecordingState(setState).then((u) => {
      if (cancelled) u();
      else off = u;
    });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend]);
  return state;
}

/**
 * Live 12-bar audio levels while `active` is true, driven by `recording-levels` events from the
 * backend. Resets to zeroed bars when inactive.
 */
export function useRecordingLevels(active = true): RecordingLevels {
  const backend = useBackend();
  const [levels, setLevels] = useState<RecordingLevels>(idleLevels);
  useEffect(() => {
    if (!active) return;
    let off: (() => void) | undefined;
    let cancelled = false;
    void backend
      .onRecordingLevels((next) => {
        if (!cancelled) setLevels(next);
      })
      .then((u) => {
        if (cancelled) u();
        else off = u;
      });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend, active]);
  return active ? levels : idleLevels;
}

/** Canonical signature of `(meetingId, state)` pairs in a queue snapshot, ignoring progress/ETA/messages. */
export function queueJobStatesSignature(queue: QueueState): string {
  return queue.jobs
    .map((j) => `${j.meetingId}:${j.state}`)
    .sort()
    .join("|");
}

export function useMeetings(): { meetings: MeetingSummary[]; reload: () => void } {
  const backend = useBackend();
  const [meetings, setMeetings] = useState<MeetingSummary[]>([]);
  const meetingsJobMapRef = useRef<Map<string, JobState | null> | null>(null);
  const reload = useCallback(() => {
    void backend.listMeetings().then((list) => {
      meetingsJobMapRef.current = new Map(list.map((m) => [m.id, m.job ?? null]));
      setMeetings(list);
    });
  }, [backend]);
  useEffect(() => {
    reload();
    let off: (() => void) | undefined;
    let cancelled = false;
    let offQueue: (() => void) | undefined;
    let offOutbox: (() => void) | undefined;
    let lastQueueSig: string | null = null;
    void backend.onMeetingsChanged(reload).then((u) => {
      if (cancelled) u();
      else off = u;
    });
    // The job chip of a meeting follows the queue, but progress/ETA/message ticks do not change it.
    void backend
      .onQueueChanged((q) => {
        const sig = queueJobStatesSignature(q);
        if (lastQueueSig === sig) return;
        const isFirst = lastQueueSig === null;
        lastQueueSig = sig;
        const loadedMap = meetingsJobMapRef.current;
        if (isFirst && loadedMap !== null) {
          const qMap = new Map(q.jobs.map((j) => [j.meetingId, j.state]));
          let matchesLoaded = q.jobs.every((j) => loadedMap.get(j.meetingId) === j.state);
          if (matchesLoaded) {
            for (const [id, state] of loadedMap) {
              if (state && state !== "done" && state !== "failed" && qMap.get(id) !== state) {
                matchesLoaded = false;
                break;
              }
            }
          }
          if (matchesLoaded) return;
        }
        reload();
      })
      .then((u) => {
        if (cancelled) u();
        else offQueue = u;
      });
    // Publish lock, reportUrl, and speaker confirmation warnings follow the outbox.
    void backend.onOutboxChanged(reload).then((u) => {
      if (cancelled) u();
      else offOutbox = u;
    });
    return () => {
      cancelled = true;
      off?.();
      offQueue?.();
      offOutbox?.();
    };
  }, [backend, reload]);
  return { meetings, reload };
}

/** The processing queue: loaded once, then replaced by every `queue-changed` event. */
export function useQueue(): QueueState | null {
  const backend = useBackend();
  const [queue, setQueue] = useState<QueueState | null>(null);
  useEffect(() => {
    let off: (() => void) | undefined;
    let cancelled = false;
    void backend.queueState().then((q) => !cancelled && setQueue(q));
    void backend.onQueueChanged(setQueue).then((u) => {
      if (cancelled) u();
      else off = u;
    });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend]);
  return queue;
}

/** Interval between automatic source list polls while the window is visible. */
export const SOURCES_POLL_INTERVAL_MS = 5_000;

export function useSources(refreshKey: unknown): {
  sources: SourceInfo[];
  refreshing: boolean;
  refresh: () => void;
} {
  const backend = useBackend();
  const [sources, setSources] = useState<SourceInfo[]>([]);
  const [refreshing, setRefreshing] = useState(false);
  const seqRef = useRef(0);
  const inflightRef = useRef(0);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const load = useCallback(
    (showLoading: boolean) => {
      const seq = ++seqRef.current;
      if (showLoading) setRefreshing(true);
      inflightRef.current += 1;
      void backend
        .listSources()
        .then((s) => {
          if (mountedRef.current && seq === seqRef.current) setSources(s);
        })
        .catch(() => {})
        .finally(() => {
          inflightRef.current -= 1;
          if (mountedRef.current && seq === seqRef.current) setRefreshing(false);
        });
    },
    [backend],
  );

  const refresh = useCallback(() => {
    load(true);
  }, [load]);

  useEffect(() => {
    // `load(false)` never sets state synchronously: only the async result does.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    load(false);
    let timer: ReturnType<typeof setInterval> | null = null;
    const stopTimer = () => {
      if (timer !== null) {
        clearInterval(timer);
        timer = null;
      }
    };
    const startTimer = () => {
      stopTimer();
      timer = setInterval(() => {
        if (typeof document !== "undefined" && document.hidden) return;
        // Skip a tick while the previous listing is still pending so calls never pile up.
        if (inflightRef.current > 0) return;
        load(false);
      }, SOURCES_POLL_INTERVAL_MS);
    };

    const isHidden = () => typeof document !== "undefined" && document.hidden;
    if (!isHidden()) startTimer();

    const onVisibilityChange = () => {
      if (isHidden()) {
        stopTimer();
      } else {
        load(false);
        startTimer();
      }
    };

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibilityChange);
    }
    return () => {
      stopTimer();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibilityChange);
      }
    };
  }, [load, refreshKey]);

  return { sources, refreshing, refresh };
}

/** The cycles and repositories: loaded once, then again on every `cycles-changed` event. */
export function useCycles(): {
  cycles: CycleListItem[] | null;
  repos: CycleRepoView[];
  /** The list of repositories has arrived; until then `repos` is empty because it is unknown. */
  reposLoaded: boolean;
  reload: () => void;
} {
  const backend = useBackend();
  const [cycles, setCycles] = useState<CycleListItem[] | null>(null);
  const [repos, setRepos] = useState<CycleRepoView[]>([]);
  const [reposLoaded, setReposLoaded] = useState(false);
  const latestRef = useRef(0);
  const reload = useCallback(() => {
    // Latest wins: a slow, older answer must not overwrite a newer one.
    const seq = ++latestRef.current;
    void backend.listCycles().then((list) => {
      if (seq === latestRef.current) setCycles(list);
    });
    void backend
      .listCycleRepos()
      .then((list) => {
        if (seq === latestRef.current) setRepos(list);
      })
      .catch(() => undefined)
      // A failed load is final for now: the switches must not stay disabled forever.
      .finally(() => setReposLoaded(true));
  }, [backend]);
  useEffect(() => {
    reload();
    let off: (() => void) | undefined;
    let cancelled = false;
    void backend.onCyclesChanged(reload).then((u) => {
      if (cancelled) u();
      else off = u;
    });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend, reload]);
  return { cycles, repos, reposLoaded, reload };
}

/** The outbox of publishing: loaded once, then replaced by every `outbox-changed` event. */
export function useOutbox(): OutboxState | null {
  const backend = useBackend();
  const [state, setState] = useState<OutboxState | null>(null);
  useEffect(() => {
    let off: (() => void) | undefined;
    let cancelled = false;
    void backend.outboxState().then((s) => !cancelled && setState(s));
    void backend.onOutboxChanged(setState).then((u) => {
      if (cancelled) u();
      else off = u;
    });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend]);
  return state;
}

/**
 * The tasks of a cycle (its GitHub issues as last read) and its topics, again on every
 * `cycles-changed` event: a pull of the repository reads the issues again.
 */
export function useCycleFacts(cycleId: string | undefined): {
  tasks: CycleTasks | null;
  topics: Topic[];
  discordGuildId: string | null;
  reload: () => void;
} {
  const backend = useBackend();
  const [tasks, setTasks] = useState<CycleTasks | null>(null);
  const [topics, setTopics] = useState<Topic[]>([]);
  const [discordGuildId, setDiscordGuildId] = useState<string | null>(null);
  const reload = useCallback(() => {
    if (!cycleId) return;
    void backend
      .cycleTasks(cycleId)
      .then(setTasks)
      .catch(() => setTasks(null));
    void backend
      .getCycle(cycleId)
      .then((d) => {
        setTopics(d.topics);
        setDiscordGuildId(d.cycle.targets.discord?.bot?.guild ?? null);
      })
      .catch(() => {
        setTopics([]);
        setDiscordGuildId(null);
      });
  }, [backend, cycleId]);
  useEffect(() => {
    reload();
    let off: (() => void) | undefined;
    let cancelled = false;
    void backend.onCyclesChanged(reload).then((u) => {
      if (cancelled) u();
      else off = u;
    });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend, reload]);
  return { tasks, topics, discordGuildId, reload };
}
