'use strict';

const path = require('path');
const logger = require('./logger');

const NATIVE_ADDONS = [
  'bulk-zip',
  'photo-exif',
  'media-pipeline',
  'photo-edit',
  'face-search',
  'office-inspect',
];

function probeNativeAddons() {
  if (process.env.PICPEAK_DISABLE_NATIVE === '1') {
    return { disabled: true, loaded: [], missing: [...NATIVE_ADDONS], total: NATIVE_ADDONS.length };
  }
  const loaded = [];
  const missing = [];
  for (const name of NATIVE_ADDONS) {
    try {
      require(path.join(__dirname, '../../native', name));
      loaded.push(name);
    } catch (err) {
      missing.push({ name, error: err.message });
    }
  }
  return { disabled: false, loaded, missing, total: NATIVE_ADDONS.length };
}

function logNativeAddonStatus() {
  const status = probeNativeAddons();
  if (status.disabled) {
    logger.info('Native addons: disabled (PICPEAK_DISABLE_NATIVE=1)');
    return status;
  }
  if (status.missing.length === 0) {
    logger.info(`Native addons: ${status.loaded.length}/${status.total} loaded (${status.loaded.join(', ')})`);
  } else {
    const missingNames = status.missing.map((m) => m.name).join(', ');
    logger.warn(
      `Native addons: ${status.loaded.length}/${status.total} loaded (${status.loaded.join(', ') || 'none'}); fallback active for: ${missingNames}`,
    );
  }
  return status;
}

module.exports = {
  NATIVE_ADDONS,
  probeNativeAddons,
  logNativeAddonStatus,
};
