#![deny(unsafe_code)]

#[forbid(unsafe_code)]
mod search;

#[cfg(not(test))]
mod napi_bindings {
    use napi::bindgen_prelude::{
        BufferSlice, Either, Float32Array, Float32ArraySlice, Float64ArraySlice,
    };
    use napi::{Error, Result, Status};
    use napi_derive::napi;

    use crate::search::{self, InvalidArg, SearchResult, FLOAT_BYTES};

    #[napi(object)]
    #[derive(Debug, Clone, PartialEq)]
    pub struct ScoredPhoto {
        pub photo_id: f64,
        pub score: f64,
    }

    impl From<SearchResult> for ScoredPhoto {
        #[inline]
        fn from(r: SearchResult) -> Self {
            Self {
                photo_id: r.photo_id,
                score: r.score,
            }
        }
    }

    impl From<InvalidArg> for Error {
        #[inline]
        fn from(err: InvalidArg) -> Self {
            Error::new(Status::InvalidArg, err.0)
        }
    }

    enum VecInput<'a> {
        F32(&'a [f32]),
        LeBytes(&'a [u8]),
    }

    fn validate_vec_input<'a>(
        input: &'a Either<BufferSlice<'a>, Float32ArraySlice<'a>>,
        name: &str,
    ) -> Result<VecInput<'a>> {
        match input {
            Either::A(buf) => {
                let bytes = buf.as_ref();
                if !bytes.len().is_multiple_of(FLOAT_BYTES) {
                    return Err(Error::new(
                        Status::InvalidArg,
                        format!(
                            "{name} byte length ({}) must be a multiple of {FLOAT_BYTES}",
                            bytes.len()
                        ),
                    ));
                }
                Ok(VecInput::LeBytes(bytes))
            }
            Either::B(arr) => Ok(VecInput::F32(arr.as_ref())),
        }
    }

    #[napi]
    pub fn dot(
        a: Either<BufferSlice, Float32ArraySlice>,
        b: Either<BufferSlice, Float32ArraySlice>,
    ) -> Result<f64> {
        let va = validate_vec_input(&a, "a")?;
        let vb = validate_vec_input(&b, "b")?;
        Ok(match (va, vb) {
            (VecInput::F32(sa), VecInput::F32(sb)) => search::dot_f32_slice(sa, sb),
            (VecInput::F32(sa), VecInput::LeBytes(bb)) => search::dot_f32_le_bytes(sa, bb),
            (VecInput::LeBytes(ba), VecInput::F32(sb)) => search::dot_f32_le_bytes(sb, ba),
            (VecInput::LeBytes(ba), VecInput::LeBytes(bb)) => search::dot_le_bytes_pair(ba, bb),
        })
    }

    #[napi]
    pub fn normalize(vec: Float32ArraySlice) -> Float32Array {
        Float32Array::new(search::normalize_f32_slice(vec.as_ref()))
    }

    #[napi]
    pub fn score_packed_embeddings(
        probe: Float32ArraySlice,
        packed_embeddings: BufferSlice,
        photo_ids: Float64ArraySlice,
        threshold: f64,
    ) -> Result<Vec<ScoredPhoto>> {
        let results = search::score_packed_embeddings(
            probe.as_ref(),
            packed_embeddings.as_ref(),
            photo_ids.as_ref(),
            threshold,
        )?;
        Ok(results.into_iter().map(ScoredPhoto::from).collect())
    }

    #[napi]
    pub fn score_embedding_buffers(
        probe: Float32ArraySlice,
        photo_ids: Float64ArraySlice,
        embeddings: Vec<BufferSlice>,
        threshold: f64,
    ) -> Result<Vec<ScoredPhoto>> {
        let results = search::score_embedding_buffers(
            probe.as_ref(),
            photo_ids.as_ref(),
            &embeddings,
            threshold,
        )?;
        Ok(results.into_iter().map(ScoredPhoto::from).collect())
    }
}
