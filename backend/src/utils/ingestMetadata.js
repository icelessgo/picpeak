'use strict';

/**
 * Single-open combined ingest metadata reader (#1561, #1733, #2305).
 *
 * Uses the native Rust `photo-exif` addon's `extractIngestMetadata()` to read
 * allow-listed camera EXIF, capture timestamp/offset, and photo credit in a
 * single File::open() and single bounded marker/chunk walk — eliminating 2
 * extra file opens/parses per photo and avoiding `exifr` FileHandle leaks.
 *
 * Falls back transparently to the original JS/exifr helpers when native is
 * disabled (`PICPEAK_DISABLE_NATIVE=1`) or unavailable.
 */

const path = require('path');
const logger = require('./logger');
const { getNativePhotoExif, exifColumn } = require('../services/photoExif');

/**
 * Format a raw CaptureMetadata object into `{ capturedAt, wall }` using the
 * exact `imageProcessor.js` server-local-TZ reviver and bounds rules.
 */
function captureFromRaw(rawCapture, { reviveExifDate, exifWallClock }) {
  const none = { capturedAt: null, wall: null };
  if (!rawCapture || typeof rawCapture !== 'object') return none;
  const candidates = [
    ['dateTimeOriginal', 'offsetTimeOriginal'],
    ['createDate', 'offsetTimeDigitized'],
    ['modifyDate', 'offsetTime'],
  ];
  const found = candidates.find(([key]) => rawCapture[key]);
  if (!found) return none;
  const [dateKey, offsetKey] = found;
  const raw = rawCapture[dateKey];
  const captureDate = typeof raw === 'string' ? reviveExifDate(raw) : raw;
  const wall = typeof raw === 'string' ? exifWallClock(raw, rawCapture[offsetKey]) : null;
  if (captureDate instanceof Date) {
    const now = new Date();
    const minDate = new Date('1990-01-01');
    if (captureDate > minDate && captureDate <= now) {
      return { capturedAt: captureDate, wall };
    }
  }
  if (typeof captureDate === 'string') {
    const parsed = new Date(captureDate);
    if (!Number.isNaN(parsed.getTime())) {
      return { capturedAt: parsed, wall };
    }
  }
  return none;
}

/**
 * Read `{ exif, capture, credit }` columns/values for an ingest path in one
 * file open when native `photo-exif` is available.
 */
async function readIngestMetadata(localPath, {
  uploadedBy = null,
  isVideo = false,
  readCredit = true,
  readExif = true,
  readCapture = true,
} = {}) {
  const { resolveCredit, creditFromMetadata } = require('../services/photoCredit');
  const { extractCapture, reviveExifDate, exifWallClock } = require('../services/imageProcessor');

  if (isVideo || !localPath) {
    const credit = readCredit ? await resolveCredit({ uploadedBy, localPath, isVideo }) : {};
    return { exif: {}, capture: null, credit };
  }

  const wantsExifCredit = readCredit && uploadedBy !== 'guest';
  const native = getNativePhotoExif();
  if (native && typeof native.extractIngestMetadata === 'function') {
    try {
      const meta = await native.extractIngestMetadata(localPath);
      const exif = readExif && meta ? { exif_json: JSON.stringify(meta.exif || {}) } : {};
      const capture = readCapture
        ? (meta ? captureFromRaw(meta.capture, { reviveExifDate, exifWallClock }) : null)
        : null;
      let credit = {};
      if (wantsExifCredit) {
        const name = meta && meta.credit
          ? creditFromMetadata({
            Artist: meta.credit.artist,
            creator: meta.credit.creator,
            Copyright: meta.credit.copyright,
          })
          : null;
        credit = name ? { credit_name: name, credit_source: 'exif' } : {};
      }
      return { exif, capture, credit };
    } catch (err) {
      logger.debug(`Native extractIngestMetadata failed for ${path.basename(String(localPath))}, falling back: ${err.message}`);
    }
  }

  const credit = wantsExifCredit ? await resolveCredit({ uploadedBy, localPath, isVideo }) : {};
  const exif = readExif ? await exifColumn(localPath) : {};
  const capture = readCapture ? await extractCapture(localPath) : null;
  return { exif, capture, credit };
}

module.exports = { readIngestMetadata, captureFromRaw };
