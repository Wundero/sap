import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react";
import {
  LocalTranscriptionSession,
  RecordingsClient,
  type LocalProviderOptions,
  type LocalTranscriptUpdate,
  type RecordingObserverState,
  type RecordingSnapshot,
  type RecordingSummary,
} from "@sam-audio/client-sdk";

const ClientContext = createContext<RecordingsClient | null>(null);

export interface SapClientProviderProps {
  client: RecordingsClient;
  children: ReactNode;
}

export function SapClientProvider({ client, children }: SapClientProviderProps) {
  return <ClientContext.Provider value={client}>{children}</ClientContext.Provider>;
}

export function useSapClient(): RecordingsClient {
  const client = useContext(ClientContext);
  if (client === null) {
    throw new Error("useSapClient must be used inside SapClientProvider");
  }
  return client;
}

export interface UseRecordingResult {
  state: RecordingObserverState;
  snapshot: RecordingSnapshot | null;
  refresh(): Promise<void>;
  remove(): Promise<void>;
  retry(policy?: Record<string, unknown>): Promise<unknown>;
}

export function useRecording(
  id: string,
  options: { after?: number } = {},
): UseRecordingResult {
  const client = useSapClient();
  const observer = useMemo(() => client.observe(id, options), [client, id, options.after]);
  const subscribe = useCallback(
    (listener: () => void) => observer.subscribe(() => listener()),
    [observer],
  );
  const getSnapshot = useCallback(() => observer.getState(), [observer]);
  const state = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);

  useEffect(() => {
    void observer.connect();
    return () => observer.close();
  }, [observer]);

  const refresh = useCallback(() => observer.refresh(), [observer]);
  const remove = useCallback(async () => {
    await client.delete(id);
    observer.close();
  }, [client, id, observer]);
  const retry = useCallback(
    (policy?: Record<string, unknown>) => client.retry(id, policy),
    [client, id],
  );
  return { state, snapshot: state.snapshot, refresh, remove, retry };
}

export interface UseRecordingsOptions {
  limit?: number;
  autoLoad?: boolean;
}

export interface UseRecordingsResult {
  items: RecordingSummary[];
  loading: boolean;
  error: string | null;
  nextCursor: string | null;
  refresh(): Promise<void>;
  loadMore(): Promise<void>;
}

export function useRecordings(options: UseRecordingsOptions = {}): UseRecordingsResult {
  const client = useSapClient();
  const [items, setItems] = useState<RecordingSummary[]>([]);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const generation = useRef(0);

  const refresh = useCallback(async () => {
    const current = ++generation.current;
    setLoading(true);
    setError(null);
    try {
      const page = await client.list({ limit: options.limit });
      if (current !== generation.current) return;
      setItems(page.items);
      setNextCursor(page.next_cursor);
    } catch (cause) {
      if (current !== generation.current) return;
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      if (current === generation.current) setLoading(false);
    }
  }, [client, options.limit]);

  const loadMore = useCallback(async () => {
    if (nextCursor === null) return;
    const current = ++generation.current;
    setLoading(true);
    setError(null);
    try {
      const page = await client.list({ limit: options.limit, cursor: nextCursor });
      if (current !== generation.current) return;
      setItems((previous) => [...previous, ...page.items]);
      setNextCursor(page.next_cursor);
    } catch (cause) {
      if (current !== generation.current) return;
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      if (current === generation.current) setLoading(false);
    }
  }, [client, nextCursor, options.limit]);

  useEffect(() => {
    if (options.autoLoad === false) return;
    void refresh();
  }, [options.autoLoad, refresh]);

  return { items, loading, error, nextCursor, refresh, loadMore };
}

export interface UseLocalTranscriptionResult {
  session: LocalTranscriptionSession;
  updates: LocalTranscriptUpdate[];
  load(): Promise<void>;
  close(): Promise<void>;
}

export function useLocalTranscription(
  options: LocalProviderOptions = {},
  onDraft?: (update: LocalTranscriptUpdate) => void | Promise<void>,
): UseLocalTranscriptionResult {
  const onDraftRef = useRef(onDraft);
  onDraftRef.current = onDraft;
  const {
    modelId,
    language,
    profile,
    provider,
    registry,
    assets,
    loadOptions,
    hasWebGpu,
  } = options;
  const session = useMemo(
    () =>
      new LocalTranscriptionSession(
        {
          modelId,
          language,
          profile,
          provider,
          registry,
          assets,
          loadOptions,
          hasWebGpu,
        },
        (update) => onDraftRef.current?.(update),
      ),
    [modelId, language, profile, provider, registry, assets, loadOptions, hasWebGpu],
  );
  const [updates, setUpdates] = useState<LocalTranscriptUpdate[]>([]);
  useEffect(() => {
    const unsubscribe = session.subscribe((update) => {
      setUpdates((previous) => {
        const index = previous.findIndex((entry) => entry.draftId === update.draftId);
        if (index === -1) return [...previous, update];
        const next = previous.slice();
        next[index] = update;
        return next;
      });
    });
    return () => {
      unsubscribe();
      void session.close();
    };
  }, [session]);
  const load = useCallback(async () => {
    await session.load();
  }, [session]);
  const close = useCallback(async () => {
    await session.close();
  }, [session]);
  return { session, updates, load, close };
}
