'use strict';

/**
 * Optional native `media-pipeline` napi-rs addon loader with safe fallback.
 *
 * Set PICPEAK_DISABLE_NATIVE=1 to force the `sharp` (libvips) path.
 * Only JPEG, PNG, and WebP still images without embedded ICC transforms,
 * animations, text/SVG/tiled watermarks, or `keepMetadata` use the native
 * Rust pipeline; everything else falls back seamlessly to `sharp`.
 */

const os = require('os');
const path = require('path');
const logger = require('./logger');

const SUPPORTED_FORMATS = new Set(['jpeg', 'jpg', 'png', 'webp']);

let cached; // undefined = not loaded yet, null = unavailable, object = addon

function getMediaConcurrency() {
  const raw = process.env.PICPEAK_MEDIA_CONCURRENCY;
  if (raw !== undefined && raw !== '') {
    const parsed = Number.parseInt(String(raw), 10);
    if (Number.isInteger(parsed) && parsed > 0) {
      return Math.max(1, Math.min(16, parsed));
    }
  }
  const cores = typeof os.availableParallelism === 'function'
    ? os.availableParallelism()
    : (os.cpus().length || 2);
  const fiveGiB = 5 * 1024 * 1024 * 1024;
  if (cores <= 4 || os.totalmem() <= fiveGiB) {
    return Math.max(1, Math.min(2, cores));
  }
  return Math.max(1, Math.min(4, cores));
}

function getNativeMediaPipeline() {
  if (process.env.PICPEAK_DISABLE_NATIVE === '1') return null;
  if (cached !== undefined) return cached;
  try {
    cached = require(path.join(__dirname, '../../native/media-pipeline'));
  } catch (err) {
    logger.debug(`Native media-pipeline addon unavailable; falling back to sharp: ${err.message}`);
    cached = null;
  }
  return cached;
}

function normalizeFormat(fmt) {
  if (!fmt || typeof fmt !== 'string') return null;
  const lower = fmt.toLowerCase();
  if (lower === 'jpg') return 'jpeg';
  return SUPPORTED_FORMATS.has(lower) ? lower : null;
}

function canUseNativeResize(metadata, settings, { focalWindow = null } = {}) {
  if (!getNativeMediaPipeline()) return false;
  if (!metadata || !settings) return false;
  if (metadata.hasProfile) return false;
  if (metadata.pages && metadata.pages > 1) return false;
  if (focalWindow) return false;
  if (!normalizeFormat(metadata.format)) return false;
  if (!normalizeFormat(settings.format)) return false;
  if (settings.fit !== 'inside' && settings.fit !== 'cover') return false;
  return true;
}

function canUseNativeWatermark(metadata, settings, { keepMetadata = false, hasStandIn = false } = {}) {
  if (!getNativeMediaPipeline()) return false;
  if (!metadata || !settings || !settings.enabled) return false;
  if (keepMetadata || hasStandIn) return false;
  if (settings.tiled) return false;
  if (!settings.logoPath) return false;
  if (metadata.pages && metadata.pages > 1) return false;
  if (!normalizeFormat(metadata.format)) return false;
  return true;
}

module.exports = {
  getNativeMediaPipeline,
  getMediaConcurrency,
  normalizeFormat,
  canUseNativeResize,
  canUseNativeWatermark,
};
