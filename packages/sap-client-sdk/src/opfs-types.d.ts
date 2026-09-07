/**
 * Ambient declarations for the OPFS SyncAccessHandle API.
 *
 * TypeScript ships these types only in `lib.webworker.d.ts`, but the SDK's
 * worker entry is compiled against the DOM lib. Browsers expose the API in
 * workers regardless; this file mirrors the real (synchronous) API so the
 * worker code typechecks without switching tsconfig libs.
 *
 * NOTE: every method on `FileSystemSyncAccessHandle` is synchronous by spec —
 * only `createSyncAccessHandle()` itself returns a Promise.
 */

interface FileSystemSyncAccessHandle {
  /** Read file content into `buffer`, at `options.at` (default: file cursor). Returns bytes read. */
  read(buffer: ArrayBuffer | ArrayBufferView, options?: { at?: number }): number;
  /** Write `buffer` to the file at `options.at` (default: file cursor). Returns bytes written. */
  write(buffer: ArrayBuffer | ArrayBufferView, options?: { at?: number }): number;
  /** Resize the file to `newSize` bytes. */
  truncate(newSize: number): void;
  /** Current file size in bytes. */
  getSize(): number;
  /** Flush pending changes to disk. */
  flush(): void;
  /** Close the handle. */
  close(): void;
}

interface FileSystemFileHandle {
  /** Open a synchronous access handle (workers only; Chromium). */
  createSyncAccessHandle(): Promise<FileSystemSyncAccessHandle>;
}

declare var FileSystemSyncAccessHandle: {
  prototype: FileSystemSyncAccessHandle;
};
