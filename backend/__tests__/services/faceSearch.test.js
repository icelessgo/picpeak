'use strict';

const vm = require('vm');
const { scoreEmbeddingRows } = require('../../src/services/faceSearch');
const { packEmbedding, unpackEmbedding, dot, normalize } = require('../../src/services/faceClustering');

describe('faceSearch.scoreEmbeddingRows', () => {
  test('filters by threshold, deduplicates by best photo score, and sorts with deterministic tie-breaking', () => {
    const probe = new Float32Array([1, 0]);
    const rows = [
      { photo_id: 10, embedding: packEmbedding([0.25, 0]) }, // below threshold
      { photo_id: 20, embedding: packEmbedding([0.8, 0]) },
      { photo_id: 10, embedding: packEmbedding([0.9, 0]) }, // beats 0.25
      { photo_id: 5, embedding: packEmbedding([0.8, 0]) }, // ties 20, lower photo_id first
      { photo_id: 30, embedding: packEmbedding([0.5, 0]) }, // exact threshold
      { photo_id: 20, embedding: packEmbedding([0.75, 0]) }, // worse than 0.8
    ];

    expect(scoreEmbeddingRows(probe, rows, 0.5)).toEqual([10, 5, 20, 30]);
  });

  test('handles unaligned Buffer and Uint8Array offsets via scratch buffer', () => {
    const probe = normalize(Float32Array.from({ length: 19 }, (_, i) => i * 0.25 - 1.5));
    const aligned = packEmbedding(probe);

    const rows = [1, 2, 3].map((pad, idx) => {
      const padded = Buffer.alloc(pad + aligned.length);
      padded.fill(0xAA, 0, pad);
      aligned.copy(padded, pad);
      const unaligned = idx === 1
        ? new Uint8Array(padded.buffer, padded.byteOffset + pad, aligned.length)
        : padded.subarray(pad);
      expect(unaligned.byteOffset % 4).toBe(pad);
      return { photo_id: idx + 1, embedding: unaligned };
    });

    expect(scoreEmbeddingRows(probe, rows, 0.99)).toEqual([1, 2, 3]);
  });

  test('supports SQLite Uint8Array, ArrayBuffer, and cross-realm Uint8Array', () => {
    const probe = new Float32Array([1, 0, 0, 0]);
    const matchBuf = packEmbedding([0.9, 0, 0, 0]);
    const u8 = new Uint8Array(matchBuf.buffer.slice(matchBuf.byteOffset, matchBuf.byteOffset + matchBuf.byteLength));
    const ab = matchBuf.buffer.slice(matchBuf.byteOffset, matchBuf.byteOffset + matchBuf.byteLength);
    const crossRealm = vm.runInNewContext('new Uint8Array(bytes)', { bytes: Array.from(matchBuf) });

    const rows = [
      { photo_id: '42', embedding: u8 },
      { photo_id: 7, embedding: ab },
      { photo_id: 12, embedding: crossRealm },
    ];

    expect(scoreEmbeddingRows(probe, rows, 0.5)).toEqual([7, 12, 42]);
  });

  test('skips null rows, malformed embeddings, wrong-length, NaN, and -Infinity safely', () => {
    const probe = new Float32Array([1, 0]);
    const rows = [
      null,
      undefined,
      { photo_id: 1, embedding: null },
      { photo_id: 2, embedding: undefined },
      { photo_id: 3, embedding: Buffer.from([1, 2, 3]) },
      { photo_id: 4, embedding: packEmbedding([0.9]) },
      { photo_id: 5, embedding: packEmbedding([0.9, 0, 0]) },
      { photo_id: 6, embedding: packEmbedding([NaN, 0]) },
      { photo_id: 7, embedding: packEmbedding([-Infinity, 0]) },
      { photo_id: 8, embedding: packEmbedding([Infinity, 0]) },
      { photo_id: 9, embedding: packEmbedding([Infinity, 0]) },
      { photo_id: 10, embedding: '@@@@\x00\x00\x00\x00' },
      { photo_id: 11, embedding: 12345 },
      { photo_id: 12, embedding: {} },
      { photo_id: 13, embedding: new Float32Array([1, 0]) },
      { photo_id: 14, embedding: [0, 0, 128, 63, 0, 0, 0, 0] },
    ];

    expect(scoreEmbeddingRows(probe, rows, -Infinity)).toEqual([8, 9]);
  });

  test('canonicalizes -0 photo_id to +0 and skips non-finite photo_id values', () => {
    const probe = new Float32Array([1, 0]);
    const negZeroOnly = scoreEmbeddingRows(probe, [{ photo_id: -0, embedding: packEmbedding([0.8, 0]) }], 0.5);
    expect(negZeroOnly.length).toBe(1);
    expect(Object.is(negZeroOnly[0], 0)).toBe(true);

    const withNonFiniteIds = scoreEmbeddingRows(probe, [
      { photo_id: 20, embedding: packEmbedding([0.8, 0]) },
      { photo_id: 'not-a-number', embedding: packEmbedding([0.8, 0]) },
      { photo_id: Infinity, embedding: packEmbedding([0.8, 0]) },
      { photo_id: 5, embedding: packEmbedding([0.8, 0]) },
    ], 0.5);
    expect(withNonFiniteIds).toEqual([5, 20]);
  });

  test('returns empty array for invalid probe, rows, or threshold', () => {
    const probe = new Float32Array([1, 0]);
    const rows = [{ photo_id: 1, embedding: packEmbedding([1, 0]) }];

    expect(scoreEmbeddingRows(new Float32Array(0), rows, 0.5)).toEqual([]);
    expect(scoreEmbeddingRows(null, rows, 0.5)).toEqual([]);
    expect(scoreEmbeddingRows({}, rows, 0.5)).toEqual([]);
    expect(scoreEmbeddingRows({ length: -1 }, rows, 0.5)).toEqual([]);
    expect(scoreEmbeddingRows(probe, [], 0.5)).toEqual([]);
    expect(scoreEmbeddingRows(probe, null, 0.5)).toEqual([]);
    expect(scoreEmbeddingRows(probe, rows, NaN)).toEqual([]);
    expect(scoreEmbeddingRows(probe, rows, undefined)).toEqual([]);
    expect(scoreEmbeddingRows(probe, rows, null)).toEqual([]);
    expect(scoreEmbeddingRows(probe, rows, Infinity)).toEqual([]);
    expect(scoreEmbeddingRows(new Float32Array([NaN, 0]), rows, 0.5)).toEqual([]);
  });
});

describe('faceClustering vector helpers', () => {
  test('dot matches scalar reference across unroll boundaries, mismatched lengths, and non-finite values', () => {
    for (const len of [0, 1, 3, 7, 8, 9, 15, 16, 17, 512]) {
      const a = Float32Array.from({ length: len }, (_, i) => ((i * 13) % 19) * 0.1 - 0.9);
      const b = Float32Array.from({ length: len }, (_, i) => ((i * 7) % 11) * 0.2 - 0.8);
      let expected = 0;
      for (let i = 0; i < len; i++) expected += a[i] * b[i];
      expect(dot(a, b)).toBeCloseTo(expected, 11);
    }

    expect(dot(new Float32Array([1, 2, 3, 4]), new Float32Array([10, 20]))).toBe(50);
    expect(Number.isNaN(dot(new Float32Array([NaN, 1]), new Float32Array([1, 1])))).toBe(true);
    expect(dot(new Float32Array([Infinity, 1]), new Float32Array([1, 1]))).toBe(Infinity);
  });

  test('normalize produces unit vector without mutating input and handles zero/empty/subnormal vectors', () => {
    const input = new Float32Array([3, 4]);
    const n = normalize(input);
    expect(n[0]).toBeCloseTo(0.6, 6);
    expect(n[1]).toBeCloseTo(0.8, 6);
    expect(Array.from(input)).toEqual([3, 4]);

    const v515 = Float32Array.from({ length: 515 }, (_, i) => Math.sin(i + 1));
    const n515 = normalize(v515);
    expect(dot(n515, n515)).toBeCloseTo(1.0, 5);

    const subnormal = new Float32Array([1e-40, 0]);
    expect(normalize(subnormal)[0]).toBeCloseTo(1.0, 6);

    const zero = new Float32Array([0, 0, 0]);
    expect(normalize(zero)).toBe(zero);
    const empty = new Float32Array(0);
    expect(normalize(empty)).toBe(empty);
  });

  test('unpackEmbedding copies into exact-sized Float32Array without slab pinning or aliasing', () => {
    const vec = new Float32Array([1.5, -2.25, 0.5, 4.0]);
    const packed = Buffer.from(packEmbedding(vec)); // pooled 8 KiB slab

    const unpackedBuf = unpackEmbedding(packed);
    expect(Array.from(unpackedBuf)).toEqual(Array.from(vec));
    expect(unpackedBuf.buffer.byteLength).toBe(vec.byteLength);
    packed.fill(0);
    expect(Array.from(unpackedBuf)).toEqual(Array.from(vec));

    const freshPacked = packEmbedding(vec);
    const u8 = new Uint8Array(freshPacked.buffer.slice(freshPacked.byteOffset, freshPacked.byteOffset + freshPacked.byteLength));
    const unpackedU8 = unpackEmbedding(u8);
    expect(Array.from(unpackedU8)).toEqual(Array.from(vec));
    expect(unpackedU8.buffer.byteLength).toBe(vec.byteLength);
    u8.fill(0);
    expect(Array.from(unpackedU8)).toEqual(Array.from(vec));

    const ab = freshPacked.buffer.slice(freshPacked.byteOffset, freshPacked.byteOffset + freshPacked.byteLength);
    const unpackedAb = unpackEmbedding(ab);
    expect(Array.from(unpackedAb)).toEqual(Array.from(vec));
    expect(unpackedAb.buffer.byteLength).toBe(vec.byteLength);
    new Uint8Array(ab).fill(0);
    expect(Array.from(unpackedAb)).toEqual(Array.from(vec));

    const padded = Buffer.concat([Buffer.from([0xFF]), freshPacked]);
    const unaligned = padded.subarray(1);
    expect(Array.from(unpackEmbedding(unaligned))).toEqual(Array.from(vec));

    expect(unpackEmbedding(Buffer.alloc(0))).toEqual(new Float32Array(0));
    expect(unpackEmbedding(null)).toBeNull();
    expect(unpackEmbedding(Buffer.from([1, 2, 3]))).toBeNull();
    expect(unpackEmbedding(new Uint8Array([1, 2, 3]))).toBeNull();
    expect(unpackEmbedding('@@@@\x00\x00\x00\x00')).toBeNull();
    expect(unpackEmbedding(12345)).toBeNull();
    expect(unpackEmbedding({})).toBeNull();
    expect(unpackEmbedding(new Float32Array([1, 2]))).toBeNull();
    expect(unpackEmbedding(new DataView(ab))).toBeNull();
    expect(unpackEmbedding([0, 0, 128, 63])).toBeNull();
  });
});
