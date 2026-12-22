use std::collections::hash_map::Entry;
use std::collections::HashMap;

pub const FLOAT_BYTES: usize = 4;

#[derive(Debug, Clone, PartialEq)]
pub struct SearchResult {
    pub photo_id: f64,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidArg(pub String);

#[inline]
fn validate_search_args(probe: &[f32], threshold: f64) -> Result<usize, InvalidArg> {
    if probe.is_empty() {
        return Err(InvalidArg("probe embedding must not be empty".to_owned()));
    }
    if !threshold.is_finite() {
        return Err(InvalidArg("threshold must be a finite number".to_owned()));
    }
    probe
        .len()
        .checked_mul(FLOAT_BYTES)
        .ok_or_else(|| InvalidArg("probe embedding length overflow".to_owned()))
}

/// 8-wide unrolled dot product over `f32` slices, accumulating in `f64` to
/// match JavaScript's `number` precision in `faceClustering.dot`.
#[inline]
pub fn dot_f32_slice(a: &[f32], b: &[f32]) -> f64 {
    let n = a.len().min(b.len());
    let (a_chunks, a_rem) = a[..n].as_chunks::<8>();
    let (b_chunks, b_rem) = b[..n].as_chunks::<8>();

    let mut s0 = 0.0_f64;
    let mut s1 = 0.0_f64;
    let mut s2 = 0.0_f64;
    let mut s3 = 0.0_f64;
    let mut s4 = 0.0_f64;
    let mut s5 = 0.0_f64;
    let mut s6 = 0.0_f64;
    let mut s7 = 0.0_f64;

    for (ac, bc) in a_chunks.iter().zip(b_chunks.iter()) {
        s0 += (ac[0] as f64) * (bc[0] as f64);
        s1 += (ac[1] as f64) * (bc[1] as f64);
        s2 += (ac[2] as f64) * (bc[2] as f64);
        s3 += (ac[3] as f64) * (bc[3] as f64);
        s4 += (ac[4] as f64) * (bc[4] as f64);
        s5 += (ac[5] as f64) * (bc[5] as f64);
        s6 += (ac[6] as f64) * (bc[6] as f64);
        s7 += (ac[7] as f64) * (bc[7] as f64);
    }

    let mut sum = ((s0 + s1) + (s2 + s3)) + ((s4 + s5) + (s6 + s7));
    for (&x, &y) in a_rem.iter().zip(b_rem.iter()) {
        sum += (x as f64) * (y as f64);
    }
    sum
}

/// 8-wide unrolled dot product between an `f32` slice and little-endian `f32`
/// bytes without copying or requiring 4-byte alignment.
#[inline]
pub fn dot_f32_le_bytes(a: &[f32], b_bytes: &[u8]) -> f64 {
    let n = a.len().min(b_bytes.len() / FLOAT_BYTES);
    let (a_chunks, a_rem) = a[..n].as_chunks::<8>();
    let (b_chunks, b_rem) = b_bytes[..n * FLOAT_BYTES].as_chunks::<{ 8 * FLOAT_BYTES }>();

    let mut s0 = 0.0_f64;
    let mut s1 = 0.0_f64;
    let mut s2 = 0.0_f64;
    let mut s3 = 0.0_f64;
    let mut s4 = 0.0_f64;
    let mut s5 = 0.0_f64;
    let mut s6 = 0.0_f64;
    let mut s7 = 0.0_f64;

    for (ac, bc) in a_chunks.iter().zip(b_chunks.iter()) {
        let b0 = f32::from_le_bytes([bc[0], bc[1], bc[2], bc[3]]);
        let b1 = f32::from_le_bytes([bc[4], bc[5], bc[6], bc[7]]);
        let b2 = f32::from_le_bytes([bc[8], bc[9], bc[10], bc[11]]);
        let b3 = f32::from_le_bytes([bc[12], bc[13], bc[14], bc[15]]);
        let b4 = f32::from_le_bytes([bc[16], bc[17], bc[18], bc[19]]);
        let b5 = f32::from_le_bytes([bc[20], bc[21], bc[22], bc[23]]);
        let b6 = f32::from_le_bytes([bc[24], bc[25], bc[26], bc[27]]);
        let b7 = f32::from_le_bytes([bc[28], bc[29], bc[30], bc[31]]);

        s0 += (ac[0] as f64) * (b0 as f64);
        s1 += (ac[1] as f64) * (b1 as f64);
        s2 += (ac[2] as f64) * (b2 as f64);
        s3 += (ac[3] as f64) * (b3 as f64);
        s4 += (ac[4] as f64) * (b4 as f64);
        s5 += (ac[5] as f64) * (b5 as f64);
        s6 += (ac[6] as f64) * (b6 as f64);
        s7 += (ac[7] as f64) * (b7 as f64);
    }

    let mut sum = ((s0 + s1) + (s2 + s3)) + ((s4 + s5) + (s6 + s7));
    let (b_rem_chunks, _) = b_rem.as_chunks::<FLOAT_BYTES>();
    for (&x, y_bytes) in a_rem.iter().zip(b_rem_chunks.iter()) {
        let y = f32::from_le_bytes(*y_bytes);
        sum += (x as f64) * (y as f64);
    }
    sum
}

/// 8-wide unrolled dot product between two little-endian `f32` byte slices
/// without copying or requiring 4-byte alignment.
#[inline]
pub fn dot_le_bytes_pair(a_bytes: &[u8], b_bytes: &[u8]) -> f64 {
    let n = (a_bytes.len() / FLOAT_BYTES).min(b_bytes.len() / FLOAT_BYTES);
    let (a_chunks, a_rem) = a_bytes[..n * FLOAT_BYTES].as_chunks::<{ 8 * FLOAT_BYTES }>();
    let (b_chunks, b_rem) = b_bytes[..n * FLOAT_BYTES].as_chunks::<{ 8 * FLOAT_BYTES }>();

    let mut s0 = 0.0_f64;
    let mut s1 = 0.0_f64;
    let mut s2 = 0.0_f64;
    let mut s3 = 0.0_f64;
    let mut s4 = 0.0_f64;
    let mut s5 = 0.0_f64;
    let mut s6 = 0.0_f64;
    let mut s7 = 0.0_f64;

    for (ac, bc) in a_chunks.iter().zip(b_chunks.iter()) {
        let a0 = f32::from_le_bytes([ac[0], ac[1], ac[2], ac[3]]);
        let a1 = f32::from_le_bytes([ac[4], ac[5], ac[6], ac[7]]);
        let a2 = f32::from_le_bytes([ac[8], ac[9], ac[10], ac[11]]);
        let a3 = f32::from_le_bytes([ac[12], ac[13], ac[14], ac[15]]);
        let a4 = f32::from_le_bytes([ac[16], ac[17], ac[18], ac[19]]);
        let a5 = f32::from_le_bytes([ac[20], ac[21], ac[22], ac[23]]);
        let a6 = f32::from_le_bytes([ac[24], ac[25], ac[26], ac[27]]);
        let a7 = f32::from_le_bytes([ac[28], ac[29], ac[30], ac[31]]);

        let b0 = f32::from_le_bytes([bc[0], bc[1], bc[2], bc[3]]);
        let b1 = f32::from_le_bytes([bc[4], bc[5], bc[6], bc[7]]);
        let b2 = f32::from_le_bytes([bc[8], bc[9], bc[10], bc[11]]);
        let b3 = f32::from_le_bytes([bc[12], bc[13], bc[14], bc[15]]);
        let b4 = f32::from_le_bytes([bc[16], bc[17], bc[18], bc[19]]);
        let b5 = f32::from_le_bytes([bc[20], bc[21], bc[22], bc[23]]);
        let b6 = f32::from_le_bytes([bc[24], bc[25], bc[26], bc[27]]);
        let b7 = f32::from_le_bytes([bc[28], bc[29], bc[30], bc[31]]);

        s0 += (a0 as f64) * (b0 as f64);
        s1 += (a1 as f64) * (b1 as f64);
        s2 += (a2 as f64) * (b2 as f64);
        s3 += (a3 as f64) * (b3 as f64);
        s4 += (a4 as f64) * (b4 as f64);
        s5 += (a5 as f64) * (b5 as f64);
        s6 += (a6 as f64) * (b6 as f64);
        s7 += (a7 as f64) * (b7 as f64);
    }

    let mut sum = ((s0 + s1) + (s2 + s3)) + ((s4 + s5) + (s6 + s7));
    let (a_rem_chunks, _) = a_rem.as_chunks::<FLOAT_BYTES>();
    let (b_rem_chunks, _) = b_rem.as_chunks::<FLOAT_BYTES>();
    for (x_bytes, y_bytes) in a_rem_chunks.iter().zip(b_rem_chunks.iter()) {
        let x = f32::from_le_bytes(*x_bytes);
        let y = f32::from_le_bytes(*y_bytes);
        sum += (x as f64) * (y as f64);
    }
    sum
}

#[inline]
pub fn normalize_f32_slice(vec: &[f32]) -> Vec<f32> {
    let (chunks, rem) = vec.as_chunks::<8>();

    let mut s0 = 0.0_f64;
    let mut s1 = 0.0_f64;
    let mut s2 = 0.0_f64;
    let mut s3 = 0.0_f64;
    let mut s4 = 0.0_f64;
    let mut s5 = 0.0_f64;
    let mut s6 = 0.0_f64;
    let mut s7 = 0.0_f64;

    for c in chunks {
        let v0 = c[0] as f64;
        let v1 = c[1] as f64;
        let v2 = c[2] as f64;
        let v3 = c[3] as f64;
        let v4 = c[4] as f64;
        let v5 = c[5] as f64;
        let v6 = c[6] as f64;
        let v7 = c[7] as f64;

        s0 += v0 * v0;
        s1 += v1 * v1;
        s2 += v2 * v2;
        s3 += v3 * v3;
        s4 += v4 * v4;
        s5 += v5 * v5;
        s6 += v6 * v6;
        s7 += v7 * v7;
    }

    let mut sum_sq = ((s0 + s1) + (s2 + s3)) + ((s4 + s5) + (s6 + s7));
    for &x in rem {
        let v = x as f64;
        sum_sq += v * v;
    }

    let norm = sum_sq.sqrt();
    if norm == 0.0 {
        return vec.to_vec();
    }

    vec.iter().map(|&x| ((x as f64) / norm) as f32).collect()
}

/// Canonicalizes `f64` keys to match JavaScript `Map` SameValueZero semantics:
/// `-0.0` maps to `+0.0` and all `NaN` bit patterns share one key.
#[inline]
fn canonical_photo_id(photo_id: f64) -> (u64, f64) {
    if photo_id == 0.0 {
        (0.0_f64.to_bits(), 0.0)
    } else if photo_id.is_nan() {
        (f64::NAN.to_bits(), f64::NAN)
    } else {
        (photo_id.to_bits(), photo_id)
    }
}

#[inline]
fn record_score(
    best_by_photo: &mut HashMap<u64, SearchResult>,
    photo_id: f64,
    score: f64,
    threshold: f64,
) {
    // Matches faceSearch.js:
    //   if (score < threshold) continue;
    //   if (score > (bestByPhoto.get(photoId) ?? -Infinity)) bestByPhoto.set(photoId, score);
    // Rejecting NaN here yields the same result because NaN > -Infinity is false.
    if score.is_nan() || score < threshold {
        return;
    }
    let (key, canonical_id) = canonical_photo_id(photo_id);
    match best_by_photo.entry(key) {
        Entry::Occupied(mut entry) => {
            if score > entry.get().score {
                entry.get_mut().score = score;
            }
        }
        Entry::Vacant(entry) => {
            if score > f64::NEG_INFINITY {
                entry.insert(SearchResult {
                    photo_id: canonical_id,
                    score,
                });
            }
        }
    }
}

#[inline]
fn finalize_scores(best_by_photo: HashMap<u64, SearchResult>) -> Vec<SearchResult> {
    let mut results: Vec<SearchResult> = best_by_photo.into_values().collect();
    results.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.photo_id.total_cmp(&b.photo_id))
    });
    results
}

pub fn score_packed_embeddings(
    probe: &[f32],
    packed_embeddings: &[u8],
    photo_ids: &[f64],
    threshold: f64,
) -> Result<Vec<SearchResult>, InvalidArg> {
    let row_bytes = validate_search_args(probe, threshold)?;
    let expected_bytes = photo_ids
        .len()
        .checked_mul(row_bytes)
        .ok_or_else(|| InvalidArg("packedEmbeddings size overflow".to_owned()))?;

    if packed_embeddings.len() != expected_bytes {
        return Err(InvalidArg(format!(
            "packedEmbeddings byte length ({}) does not match photoIds.length * probe.length * {FLOAT_BYTES} ({expected_bytes})",
            packed_embeddings.len()
        )));
    }

    if photo_ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut best_by_photo = HashMap::new();
    for (&photo_id, row) in photo_ids
        .iter()
        .zip(packed_embeddings.chunks_exact(row_bytes))
    {
        let score = dot_f32_le_bytes(probe, row);
        record_score(&mut best_by_photo, photo_id, score, threshold);
    }

    Ok(finalize_scores(best_by_photo))
}

pub fn score_embedding_buffers<B: AsRef<[u8]>>(
    probe: &[f32],
    photo_ids: &[f64],
    embeddings: &[B],
    threshold: f64,
) -> Result<Vec<SearchResult>, InvalidArg> {
    let expected_row_bytes = validate_search_args(probe, threshold)?;
    if photo_ids.len() != embeddings.len() {
        return Err(InvalidArg(format!(
            "photoIds length ({}) does not match embeddings length ({})",
            photo_ids.len(),
            embeddings.len()
        )));
    }

    if photo_ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut best_by_photo = HashMap::new();
    for (&photo_id, buf) in photo_ids.iter().zip(embeddings.iter()) {
        let bytes = buf.as_ref();
        if bytes.len() != expected_row_bytes {
            continue;
        }
        let score = dot_f32_le_bytes(probe, bytes);
        record_score(&mut best_by_photo, photo_id, score, threshold);
    }

    Ok(finalize_scores(best_by_photo))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(vec: &[f32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(vec.len() * FLOAT_BYTES);
        for &v in vec {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    #[test]
    fn dot_matches_reference_all_variants() {
        let a: Vec<f32> = (0..19).map(|i| (i as f32) * 0.25 - 1.5).collect();
        let b: Vec<f32> = (0..19)
            .map(|i| ((i * 7 % 11) as f32) * 0.1 - 0.4)
            .collect();
        let a_bytes = pack(&a);
        let b_bytes = pack(&b);

        let expected: f64 = a
            .iter()
            .zip(b.iter())
            .map(|(&x, &y)| (x as f64) * (y as f64))
            .sum();

        let eps = 1e-12;
        assert!((dot_f32_slice(&a, &b) - expected).abs() < eps);
        assert!((dot_f32_le_bytes(&a, &b_bytes) - expected).abs() < eps);
        assert!((dot_f32_le_bytes(&b, &a_bytes) - expected).abs() < eps);
        assert!((dot_le_bytes_pair(&a_bytes, &b_bytes) - expected).abs() < eps);
    }

    #[test]
    fn dot_truncates_to_shorter_length() {
        let a = [1.0_f32, 2.0, 3.0, 4.0];
        let b = [10.0_f32, 20.0];
        assert_eq!(dot_f32_slice(&a, &b), 50.0);
        assert_eq!(dot_f32_le_bytes(&a, &pack(&b)), 50.0);
        assert_eq!(dot_le_bytes_pair(&pack(&a), &pack(&b)), 50.0);
        assert_eq!(dot_f32_slice(&[], &b), 0.0);
    }

    #[test]
    fn dot_handles_unaligned_byte_slice() {
        let a = [1.5_f32, -2.0, 3.25, 0.5, 4.0, -1.0, 2.0, 0.25, -0.75];
        let mut padded = vec![0xAA_u8];
        padded.extend_from_slice(&pack(&a));
        let unaligned = &padded[1..];
        let expected = dot_f32_slice(&a, &a);
        assert!((dot_f32_le_bytes(&a, unaligned) - expected).abs() < 1e-12);
        assert!((dot_le_bytes_pair(unaligned, unaligned) - expected).abs() < 1e-12);
    }

    #[test]
    fn normalize_unit_and_zero_and_empty() {
        let v = [3.0_f32, 4.0];
        let n = normalize_f32_slice(&v);
        assert!((n[0] - 0.6_f32).abs() < 1e-7);
        assert!((n[1] - 0.8_f32).abs() < 1e-7);

        let zero = [0.0_f32, -0.0, 0.0];
        let nz = normalize_f32_slice(&zero);
        assert_eq!(nz.len(), 3);
        assert_eq!(nz[0].to_bits(), 0.0_f32.to_bits());
        assert_eq!(nz[1].to_bits(), (-0.0_f32).to_bits());
        assert_eq!(nz[2].to_bits(), 0.0_f32.to_bits());

        assert!(normalize_f32_slice(&[]).is_empty());
    }

    #[test]
    fn score_packed_dedup_filter_sort_tiebreak() {
        let probe = [1.0_f32, 0.0];
        let rows = [
            [0.25_f32, 0.0], // photo 10 -> 0.25 (below)
            [0.8_f32, 0.0],  // photo 20 -> 0.8
            [0.9_f32, 0.0],  // photo 10 -> 0.9 (beats 0.25)
            [0.8_f32, 0.0],  // photo 5  -> 0.8 (tie with 20, lower id first)
            [0.5_f32, 0.0],  // photo 30 -> 0.5 (exact threshold, included)
            [0.75_f32, 0.0], // photo 20 -> 0.75 (worse than 0.8)
        ];
        let mut packed = Vec::new();
        for r in &rows {
            packed.extend_from_slice(&pack(r));
        }
        let ids = [10.0, 20.0, 10.0, 5.0, 30.0, 20.0];

        let out = score_packed_embeddings(&probe, &packed, &ids, 0.5)
            .expect("valid packed input");
        assert_eq!(
            out,
            vec![
                SearchResult {
                    photo_id: 10.0,
                    score: 0.9_f32 as f64,
                },
                SearchResult {
                    photo_id: 5.0,
                    score: 0.8_f32 as f64,
                },
                SearchResult {
                    photo_id: 20.0,
                    score: 0.8_f32 as f64,
                },
                SearchResult {
                    photo_id: 30.0,
                    score: 0.5,
                },
            ]
        );
    }

    #[test]
    fn score_packed_validation_errors() {
        let packed = pack(&[1.0_f32, 2.0]);
        assert!(score_packed_embeddings(&[], &[], &[], 0.5).is_err());
        assert!(score_packed_embeddings(&[1.0, 0.0], &packed, &[1.0], f64::NAN).is_err());
        assert!(score_packed_embeddings(&[1.0, 0.0], &packed, &[1.0], f64::INFINITY).is_err());
        assert!(score_packed_embeddings(&[1.0, 0.0], &packed, &[1.0], f64::NEG_INFINITY).is_err());
        assert!(score_packed_embeddings(&[1.0, 0.0], &packed[..7], &[1.0], 0.5).is_err());
        assert!(score_packed_embeddings(&[1.0, 0.0], &packed, &[1.0, 2.0], 0.5).is_err());
        assert!(score_packed_embeddings(&[1.0, 0.0], &[], &[], 0.5)
            .expect("empty batch is valid")
            .is_empty());
    }

    #[test]
    fn score_buffers_skips_bad_lengths_and_dedups() {
        let probe = [1.0_f32, 0.0];
        let embeddings = vec![
            vec![1_u8, 2, 3],           // not multiple of 4 -> skip
            pack(&[0.9_f32]),           // wrong dim -> skip
            pack(&[0.9_f32, 0.0, 0.0]), // wrong dim -> skip
            pack(&[0.7_f32, 0.0]),      // photo -0.0 -> canonical +0.0
            pack(&[0.8_f32, 0.0]),      // photo +0.0 -> beats 0.7
            pack(&[0.8_f32, 0.0]),      // photo 2.0 -> tie with 0.0
            pack(&[f32::NAN, 0.0]),     // photo 3.0 -> NaN skipped
        ];
        let ids = [1.0, 1.0, 1.0, -0.0, 0.0, 2.0, 3.0];

        let out = score_embedding_buffers(&probe, &ids, &embeddings, 0.5)
            .expect("valid buffer input");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].photo_id.to_bits(), 0.0_f64.to_bits());
        assert_eq!(out[0].score, 0.8_f32 as f64);
        assert_eq!(out[1].photo_id, 2.0);
        assert_eq!(out[1].score, 0.8_f32 as f64);

        assert!(score_embedding_buffers(&probe, &[1.0], &embeddings, 0.5).is_err());
    }
}
