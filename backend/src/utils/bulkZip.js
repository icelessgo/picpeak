'use strict';

/**
 * Optional native `bulk-zip` napi-rs addon loader with safe fallback.
 *
 * Set PICPEAK_DISABLE_NATIVE=1 to force the pure-JS `archiver` path.
 * Local-filesystem builds (`LocalFsStorage` or external file paths) and
 * rendered in-memory Buffers take the native Rust `buildZipFile` path;
 * S3 streams and stubbed test storages fall back cleanly to `archiver`.
 */

const fs = require('fs');
const path = require('path');
const logger = require('./logger');

const originalCreateWriteStream = fs.createWriteStream;

let cached; // undefined = not loaded yet, null = unavailable, object = addon

function canUseNativeZipWriter() {
  return Boolean(getNativeBulkZip() && fs.createWriteStream === originalCreateWriteStream);
}

function getNativeBulkZip() {
  if (process.env.PICPEAK_DISABLE_NATIVE === '1') return null;
  if (cached !== undefined) return cached;
  try {
    cached = require(path.join(__dirname, '../../native/bulk-zip'));
  } catch (err) {
    logger.debug(`Native bulk-zip addon unavailable; falling back to archiver: ${err.message}`);
    cached = null;
  }
  return cached;
}

function isLocalStorageUnstubbed(storage) {
  return Boolean(
    storage
    && storage.kind?.() === 'local'
    && typeof storage._resolve === 'function'
    && !Object.prototype.hasOwnProperty.call(storage, 'get')
  );
}

/**
 * Return the absolute filesystem path for a storage key ONLY when backed by
 * a real `LocalFsStorage` instance (never for S3 or stubbed test storages).
 */
function resolveLocalStorageFile(storage, key) {
  if (!isLocalStorageUnstubbed(storage)) return null;
  return storage._resolve(key);
}

/** Convert an optional Date/number into a finite Unix epoch ms or undefined. */
function toDateMs(date) {
  if (date instanceof Date) {
    const ms = date.getTime();
    return Number.isFinite(ms) ? ms : undefined;
  }
  if (typeof date === 'number' && Number.isFinite(date)) return date;
  return undefined;
}

const DEFAULT_STREAM_CHUNK_SIZE = 65536;
const DEFAULT_MAX_PENDING_BUFFER_BYTES = 2 * 1024 * 1024;
const DEFAULT_IDLE_TIMEOUT_MS = (() => {
  const n = Number.parseInt(process.env.ZIP_STREAM_IDLE_TIMEOUT_MS, 10);
  return Number.isFinite(n) && n > 0 ? n : 10 * 60 * 1000;
})();

/**
 * Create a streaming native `ZipStreamWriter` pumped into an HTTP response
 * using a single reusable 64 KiB Buffer (`nextChunkInto`), avoiding per-chunk
 * heap allocations while keeping strict backpressure and abort semantics.
 *
 * For real `Writable` responses (`typeof res.cork === 'function'`), each chunk
 * write awaits its callback before reusing the 64 KiB Buffer so bytes are never
 * overwritten while still queued in Node/libuv. For minimal mock responses in
 * unit tests that lack a write callback, a slice copy is written instead.
 */
function createNativeZipStream(res, {
  options = {},
  chunkSize = DEFAULT_STREAM_CHUNK_SIZE,
  idleMs = DEFAULT_IDLE_TIMEOUT_MS,
  maxBytes = 0,
  maxPendingBufferBytes = DEFAULT_MAX_PENDING_BUFFER_BYTES,
  onError = null,
} = {}) {
  const native = getNativeBulkZip();
  if (!native || typeof native.ZipStreamWriter !== 'function') return null;

  const writer = new native.ZipStreamWriter(options);
  const reusableChunk = Buffer.allocUnsafe(chunkSize);
  const isRealWritable = typeof res.cork === 'function';

  let stopped = false;
  let finalized = false;
  let pumpStarted = false;
  let pumpPromise = null;
  let emittedBytes = 0;
  let addedBufferBytes = 0;
  let roomWaiters = [];
  let cancelPendingWrite = null;

  const wakeRoomWaiters = () => {
    if (!roomWaiters.length) return;
    const waiters = roomWaiters;
    roomWaiters = [];
    for (const resolve of waiters) resolve();
  };

  const stop = (err, { destroyRes = false } = {}) => {
    if (stopped) return;
    stopped = true;
    try { writer.abort(); } catch { /* already aborted */ }
    if (cancelPendingWrite) {
      const wake = cancelPendingWrite;
      cancelPendingWrite = null;
      wake();
    }
    wakeRoomWaiters();
    if (err && typeof onError === 'function') {
      onError(err);
    } else if (destroyRes && !res.destroyed) {
      res.destroy(err instanceof Error ? err : undefined);
    }
  };

  const onDrain = () => wakeRoomWaiters();
  const onClose = () => {
    if (!res.writableFinished && !res.writableEnded && !stopped) {
      stop(null, { destroyRes: false });
    }
  };

  if (typeof res.on === 'function') {
    res.on('drain', onDrain);
    res.on('close', onClose);
  }
  const cleanupListeners = () => {
    if (typeof res.removeListener === 'function') {
      res.removeListener('drain', onDrain);
      res.removeListener('close', onClose);
    }
  };

  if (idleMs > 0 && typeof res.setTimeout === 'function') {
    res.setTimeout(idleMs, () => {
      if (!res.writableNeedDrain || res.destroyed) return;
      logger.warn('Streamed archive response ended: client stopped reading', { idleMs });
      res.destroy();
    });
  }

  const writeChunk = (slice) => new Promise((resolve, reject) => {
    if (stopped || res.destroyed) {
      resolve(false);
      return;
    }
    if (!isRealWritable) {
      res.write(Buffer.from(slice));
      resolve(true);
      return;
    }
    let settled = false;
    const finish = (ok, err) => {
      if (settled) return;
      settled = true;
      cancelPendingWrite = null;
      if (err) reject(err);
      else resolve(ok);
    };
    cancelPendingWrite = () => finish(false);
    res.write(slice, (err) => finish(!err, err));
  });

  const startPump = () => {
    if (pumpStarted || stopped) return;
    pumpStarted = true;
    pumpPromise = (async () => {
      try {
        while (!stopped) {
          const n = await writer.nextChunkInto(reusableChunk);
          if (stopped) break;
          if (n === 0) {
            if (!res.destroyed && !res.writableEnded) res.end();
            break;
          }
          emittedBytes += n;
          if (maxBytes > 0 && emittedBytes > maxBytes) {
            const err = new Error('archive over the size cap');
            err.code = 'ZIP_TOO_LARGE';
            err.streamedBytes = emittedBytes;
            stop(err, { destroyRes: true });
            break;
          }
          wakeRoomWaiters();
          const ok = await writeChunk(reusableChunk.subarray(0, n));
          if (!ok) break;
          wakeRoomWaiters();
        }
      } catch (err) {
        if (!stopped) stop(err, { destroyRes: true });
      } finally {
        cleanupListeners();
        wakeRoomWaiters();
        try { writer.abort(); } catch { /* noop */ }
      }
    })();
  };

  return {
    addFile(name, filePath, date) {
      if (stopped) return;
      writer.addFile(name, filePath, toDateMs(date));
      startPump();
    },
    addBuffer(name, data, date) {
      if (stopped) return;
      const buf = Buffer.isBuffer(data) ? data : Buffer.from(data);
      addedBufferBytes += buf.length;
      writer.addBuffer(name, buf, toDateMs(date));
      startPump();
    },
    async room() {
      while (
        !stopped
        && !res.destroyed
        && (res.writableNeedDrain || (addedBufferBytes - emittedBytes) >= maxPendingBufferBytes)
      ) {
        await new Promise((resolve) => { roomWaiters.push(resolve); });
      }
      return !stopped && !res.destroyed;
    },
    async finalize() {
      if (stopped) return;
      if (!finalized) {
        finalized = true;
        writer.finalize();
        startPump();
      }
      if (pumpPromise) await pumpPromise;
    },
    abort() {
      cleanupListeners();
      stop(null, { destroyRes: false });
    },
    isStopped: () => stopped,
    getEmittedBytes: () => emittedBytes,
  };
}

module.exports = {
  getNativeBulkZip,
  canUseNativeZipWriter,
  isLocalStorageUnstubbed,
  resolveLocalStorageFile,
  toDateMs,
  createNativeZipStream,
};
