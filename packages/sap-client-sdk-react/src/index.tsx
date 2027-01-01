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
import {
  createLocalTranscriber,
  type LocalTranscribeOptions,
  type LocalTranscriber,
  type LocalTranscriberAudio,
  type LocalTranscriberOptions,
  type LocalTranscriptionResult,
  type ModelDownloadProgress,
} from "@sam-audio/client-sdk/local";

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

export interface UseLocalTranscriberOptions extends LocalTranscriberOptions {
  /** Start creating the transcriber on mount. Default true. */
  autoCreate?: boolean;
}

export interface UseLocalTranscriberResult {
  transcriber: LocalTranscriber | null;
  loading: boolean;
  progress: ModelDownloadProgress | null;
  error: string | null;
  transcribe(
    audio: LocalTranscriberAudio,
    options?: LocalTranscribeOptions,
  ): Promise<LocalTranscriptionResult>;
  close(): Promise<void>;
}

/**
 * React binding for `createLocalTranscriber`: loads on mount, reports download
 * progress/errors, keeps the latest transcriber, and closes it on unmount.
 * Makes no sap server requests; only model downloads.
 */
export {
  useVoiceEvents,
  useVoiceSession,
  useVoiceSessionState,
  useVoiceTranscript,
  useVoiceTurns,
  useVoiceInterruptions,
  useVoiceBackchannels,
  useVoiceWake,
  useVoiceMetrics,
} from "./voice";
export type {
  UseVoiceSessionResult,
  UseVoiceSessionSettings,
  UseVoiceTranscriptResult,
  UseVoiceTurnsResult,
  UseVoiceInterruptionsResult,
  UseVoiceBackchannelsResult,
  UseVoiceWakeResult,
  UseVoiceMetricsResult,
  VoiceSessionHandlers,
} from "./voice";

export function useLocalTranscriber(
  options: UseLocalTranscriberOptions = {},
): UseLocalTranscriberResult {
  const optionsRef = useRef(options);
  optionsRef.current = options;
  const onProgressRef = useRef(options.onProgress);
  onProgressRef.current = options.onProgress;
  const generation = useRef(0);
  const transcriberRef = useRef<LocalTranscriber | null>(null);
  const [transcriber, setTranscriber] = useState<LocalTranscriber | null>(null);
  const [loading, setLoading] = useState(options.autoCreate !== false);
  const [progress, setProgress] = useState<ModelDownloadProgress | null>(null);
  const [error, setError] = useState<string | null>(null);

  const expectedKey = options.expectedLanguages?.join(",");
  const termsKey = options.terms?.join("\u0000");
  const {
    autoCreate,
    model,
    language,
    mode,
    retainAudio,
    registry,
    assets,
    direct,
    fetch,
    baseUrl,
    mirrors,
    cache,
    cacheName,
    signal,
    validateChecksums,
    threads,
    beam,
    lowCpu,
    autoDetectMs,
    wasmBaseUrl,
    loadRuntimeAsset,
    worker,
    workerUrl,
    createBackend,
    tinyAsrBackend,
    loadOptions,
  } = options;

  useEffect(() => {
    const current = ++generation.current;
    const previous = transcriberRef.current;
    transcriberRef.current = null;
    setTranscriber(null);
    if (previous !== null) void previous.close();
    if (autoCreate === false) {
      setLoading(false);
      return;
    }
    setLoading(true);
    setError(null);
    setProgress(null);
    const currentOptions = optionsRef.current;
    createLocalTranscriber({
      ...currentOptions,
      ...(expectedKey === undefined ? {} : { expectedLanguages: currentOptions.expectedLanguages }),
      ...(termsKey === undefined ? {} : { terms: currentOptions.terms }),
      onProgress: (entry) => {
        if (generation.current !== current) return;
        setProgress(entry);
        onProgressRef.current?.(entry);
      },
    }).then(
      (created) => {
        if (generation.current !== current) {
          void created.close();
          return;
        }
        transcriberRef.current = created;
        setTranscriber(created);
        setLoading(false);
      },
      (cause: unknown) => {
        if (generation.current !== current) return;
        setError(cause instanceof Error ? cause.message : String(cause));
        setLoading(false);
      },
    );
    return () => {
      if (generation.current === current) generation.current += 1;
      const active = transcriberRef.current;
      transcriberRef.current = null;
      if (active !== null) void active.close();
    };
  }, [
    autoCreate,
    model,
    language,
    expectedKey,
    termsKey,
    mode,
    retainAudio,
    registry,
    assets,
    direct,
    fetch,
    baseUrl,
    mirrors,
    cache,
    cacheName,
    signal,
    validateChecksums,
    threads,
    beam,
    lowCpu,
    autoDetectMs,
    wasmBaseUrl,
    loadRuntimeAsset,
    worker,
    workerUrl,
    createBackend,
    tinyAsrBackend,
    loadOptions,
  ]);

  const transcribe = useCallback(
    async (audio: LocalTranscriberAudio, callOptions?: LocalTranscribeOptions) => {
      const active = transcriberRef.current;
      if (active === null) throw new Error("local transcriber is not ready");
      return active.transcribe(audio, callOptions);
    },
    [],
  );
  const close = useCallback(async () => {
    generation.current += 1;
    const active = transcriberRef.current;
    transcriberRef.current = null;
    setTranscriber(null);
    setLoading(false);
    setError(null);
    await active?.close();
  }, []);
  return { transcriber, loading, progress, error, transcribe, close };
}
