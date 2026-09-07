/**
 * IndexedDB-backed `OPFSStore` for browsers without `FileSystemSyncAccessHandle`
 * (Firefox, Safari). Survives browser restarts but is NOT tab-crash durable.
 *
 * Layout: database `sap-sessions`, object store `sessions` keyed by
 * `sessionId`, records `{ sessionId, state, frames }` where `frames` maps
 * `seq -> framed ArrayBuffer`. `pendingChunks[].offset`/`length` are unused
 * in this backend (frames are stored whole).
 */

import { cloneStoreState, createInitialStoreState } from "./opfs-store";
import type { OPFSStore, StoreState } from "./opfs-store";

const DB_NAME = "sap-sessions";
const STORE_NAME = "sessions";
const DB_VERSION = 1;

/** One session's record in IndexedDB. */
interface SessionRecord {
  sessionId: string;
  state: StoreState;
  frames: Map<number, ArrayBuffer>;
}

/**
 * IndexedDB-backed chunk store. Only construct via {@link createIndexedDbStore}
 * in environments where `indexedDB` exists.
 */
export class IndexedDbStore implements OPFSStore {
  private db: IDBDatabase | null = null;
  private sessionId: string | null = null;

  public async init(sessionId: string): Promise<void> {
    this.db = await openDatabase();
    this.sessionId = sessionId;
    const existing = await readRecord(this.db, sessionId);
    if (existing === undefined) {
      await writeRecord(this.db, {
        sessionId,
        state: createInitialStoreState(),
        frames: new Map(),
      });
    }
  }

  public async appendChunk(frame: ArrayBuffer): Promise<void> {
    const record = await this.requireRecord();
    const seq = new DataView(frame).getUint32(0);
    record.frames.set(seq, frame);
    record.state.pendingChunks.push({ seq, offset: 0, length: frame.byteLength });
    await this.writeRecord(record);
  }

  public async getUnackedChunks(): Promise<ArrayBuffer[]> {
    const record = await this.requireRecord();
    const result: ArrayBuffer[] = [];
    for (const pending of record.state.pendingChunks) {
      if (pending.seq <= record.state.highestAckedSequence) continue;
      const frame = record.frames.get(pending.seq);
      if (frame === undefined) {
        throw new Error(`frame for seq ${pending.seq} missing from store`);
      }
      result.push(frame);
    }
    return result;
  }

  public async pruneChunks(watermark: number): Promise<void> {
    const record = await this.requireRecord();
    record.state.highestAckedSequence = watermark - 1;
    for (const pending of record.state.pendingChunks) {
      if (pending.seq < watermark) record.frames.delete(pending.seq);
    }
    record.state.pendingChunks = record.state.pendingChunks.filter((p) => p.seq >= watermark);
    await this.writeRecord(record);
  }

  public async getState(): Promise<StoreState> {
    return cloneStoreState((await this.requireRecord()).state);
  }

  public async updateState(partial: Partial<StoreState>): Promise<void> {
    const record = await this.requireRecord();
    record.state = { ...record.state, ...partial };
    await this.writeRecord(record);
  }

  public async deleteSession(): Promise<void> {
    const { db, sessionId } = this.requireSession();
    await deleteRecord(db, sessionId);
    this.sessionId = null;
  }

  private async requireRecord(): Promise<SessionRecord> {
    const { db, sessionId } = this.requireSession();
    const record = await readRecord(db, sessionId);
    if (record === undefined) {
      throw new Error(`no session data for ${sessionId}`);
    }
    return record;
  }

  private requireSession(): { db: IDBDatabase; sessionId: string } {
    if (this.db === null || this.sessionId === null) {
      throw new Error("store not initialized: call init() first");
    }
    return { db: this.db, sessionId: this.sessionId };
  }

  private async writeRecord(record: SessionRecord): Promise<void> {
    await writeRecord(this.requireSession().db, record);
  }
}

/** Create the IndexedDB backend. Throws if `indexedDB` is unavailable. */
export function createIndexedDbStore(): OPFSStore {
  if (typeof indexedDB === "undefined") {
    throw new Error("IndexedDB is not supported in this environment");
  }
  return new IndexedDbStore();
}

function openDatabase(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(DB_NAME, DB_VERSION);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains(STORE_NAME)) {
        db.createObjectStore(STORE_NAME, { keyPath: "sessionId" });
      }
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error("failed to open IndexedDB"));
  });
}

async function readRecord(db: IDBDatabase, sessionId: string): Promise<SessionRecord | undefined> {
  const tx = db.transaction(STORE_NAME, "readonly");
  const request: IDBRequest<SessionRecord | undefined> = tx.objectStore(STORE_NAME).get(sessionId);
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error("IndexedDB read failed"));
  });
}

async function writeRecord(db: IDBDatabase, record: SessionRecord): Promise<void> {
  const tx = db.transaction(STORE_NAME, "readwrite");
  tx.objectStore(STORE_NAME).put(record);
  await transactionComplete(tx);
}

async function deleteRecord(db: IDBDatabase, sessionId: string): Promise<void> {
  const tx = db.transaction(STORE_NAME, "readwrite");
  tx.objectStore(STORE_NAME).delete(sessionId);
  await transactionComplete(tx);
}

function transactionComplete(tx: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error ?? new Error("IndexedDB transaction failed"));
    tx.onabort = () => reject(tx.error ?? new Error("IndexedDB transaction aborted"));
  });
}
