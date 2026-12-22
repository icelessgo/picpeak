use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use crc32fast::Hasher;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use napi::{Error, Status};

use crate::zip_format::{
  build_central_directory_bytes, build_data_descriptor, build_local_file_header, date_ms_to_dos,
  needs_zip64_lfh_for_size, now_to_dos, sanitize_and_validate_entry_name, system_time_to_dos,
  CentralEntryMeta, ZipConfig, FLAG_DATA_DESCRIPTOR, FLAG_UTF8, METHOD_STORE, ZIP64_U32_LIMIT,
};

pub const STREAM_DEFAULT_BUFFER_SIZE: usize = 65_536;
const MAX_BUFFERED_CHUNKS: usize = 8;
const MIN_MAX_BUFFERED_BYTES: usize = 256 * 1024;
const MAX_MAX_BUFFERED_BYTES: usize = 1024 * 1024;
const MAX_RECYCLED_CHUNKS: usize = MAX_BUFFERED_CHUNKS;
const MAX_QUEUED_COMMANDS: usize = 65_536;
const MAX_QUEUED_BUFFER_BYTES: usize = 128 * 1024 * 1024;

pub struct ChunkOutput {
  pub buf: Vec<u8>,
  pub offset: usize,
  pub len: usize,
  pub recycle: bool,
}

enum StreamCommand {
  AddFile {
    name: String,
    name_bytes: Vec<u8>,
    is_dir: bool,
    path: PathBuf,
    explicit_dos_time: Option<u32>,
  },
  AddBuffer {
    name_bytes: Vec<u8>,
    is_dir: bool,
    data: Vec<u8>,
    explicit_dos_time: Option<u32>,
  },
  Finalize,
}

struct StreamState {
  commands: VecDeque<StreamCommand>,
  queued_buffer_bytes: usize,
  chunks: VecDeque<Vec<u8>>,
  partial: Option<(Vec<u8>, usize)>,
  recycle_pool: Vec<Vec<u8>>,
  buffered_bytes: usize,
  finalized: bool,
  eof: bool,
  aborted: bool,
  fatal_error: Option<String>,
  worker_started: bool,
  next_ticket: u64,
  serving_ticket: u64,
}

pub struct StreamShared {
  state: Mutex<StreamState>,
  worker_handle: Mutex<Option<JoinHandle<()>>>,
  cv_worker: Condvar,
  cv_consumer: Condvar,
  config: ZipConfig,
  max_buffered_bytes: usize,
  max_recycled_buf_cap: usize,
}

impl StreamShared {
  pub fn new(config: ZipConfig) -> Self {
    let max_buffered_bytes = (config.buffer_size.saturating_mul(4))
      .clamp(MIN_MAX_BUFFERED_BYTES, MAX_MAX_BUFFERED_BYTES);
    let max_recycled_buf_cap = config.buffer_size.saturating_mul(2);
    Self {
      state: Mutex::new(StreamState {
        commands: VecDeque::new(),
        queued_buffer_bytes: 0,
        chunks: VecDeque::new(),
        partial: None,
        recycle_pool: Vec::new(),
        buffered_bytes: 0,
        finalized: false,
        eof: false,
        aborted: false,
        fatal_error: None,
        worker_started: false,
        next_ticket: 0,
        serving_ticket: 0,
      }),
      worker_handle: Mutex::new(None),
      cv_worker: Condvar::new(),
      cv_consumer: Condvar::new(),
      config,
      max_buffered_bytes,
      max_recycled_buf_cap,
    }
  }

  fn lock_state(&self) -> MutexGuard<'_, StreamState> {
    match self.state.lock() {
      Ok(guard) => guard,
      Err(poisoned) => poisoned.into_inner(),
    }
  }

  fn lock_worker_handle(&self) -> MutexGuard<'_, Option<JoinHandle<()>>> {
    match self.worker_handle.lock() {
      Ok(guard) => guard,
      Err(poisoned) => poisoned.into_inner(),
    }
  }

  fn ensure_worker_locked(self: &Arc<Self>, state: &mut StreamState) -> napi::Result<()> {
    if state.worker_started || state.aborted {
      return Ok(());
    }
    state.worker_started = true;
    let shared = Arc::clone(self);
    let handle = thread::Builder::new()
      .name("bulk-zip-stream".to_owned())
      .spawn(move || {
        worker_loop(shared);
      })
      .map_err(|e| {
        state.worker_started = false;
        Error::new(
          Status::GenericFailure,
          format!("Failed to spawn ZIP stream worker thread: {e}"),
        )
      })?;
    let mut handle_slot = self.lock_worker_handle();
    *handle_slot = Some(handle);
    Ok(())
  }

  pub fn add_file(
    self: &Arc<Self>,
    raw_name: String,
    file_path: String,
    date_ms: Option<f64>,
  ) -> napi::Result<()> {
    let explicit_dos_time = match date_ms {
      Some(ms) => Some(date_ms_to_dos(ms)?),
      None => None,
    };
    let sanitized = sanitize_and_validate_entry_name(&raw_name)?;
    let is_dir = sanitized.ends_with('/');
    let name_bytes = sanitized.as_bytes().to_vec();

    let mut state = self.lock_state();
    if state.finalized {
      return Err(Error::new(
        Status::InvalidArg,
        "Cannot add entry after finalize() has been called",
      ));
    }
    if state.aborted {
      return Err(Error::new(
        Status::GenericFailure,
        "Cannot add entry to an aborted ZipStreamWriter",
      ));
    }
    if let Some(ref err) = state.fatal_error {
      return Err(Error::new(Status::GenericFailure, err.clone()));
    }
    if state.commands.len() >= MAX_QUEUED_COMMANDS {
      return Err(Error::new(
        Status::GenericFailure,
        format!(
          "ZipStreamWriter command queue limit exceeded ({MAX_QUEUED_COMMANDS} pending entries)"
        ),
      ));
    }

    state.commands.push_back(StreamCommand::AddFile {
      name: sanitized,
      name_bytes,
      is_dir,
      path: PathBuf::from(file_path),
      explicit_dos_time,
    });
    self.ensure_worker_locked(&mut state)?;
    self.cv_worker.notify_one();
    Ok(())
  }

  pub fn add_buffer(
    self: &Arc<Self>,
    raw_name: String,
    data: &[u8],
    date_ms: Option<f64>,
  ) -> napi::Result<()> {
    let explicit_dos_time = match date_ms {
      Some(ms) => Some(date_ms_to_dos(ms)?),
      None => None,
    };
    let sanitized = sanitize_and_validate_entry_name(&raw_name)?;
    let is_dir = sanitized.ends_with('/');
    let name_bytes = sanitized.as_bytes().to_vec();
    let data_len = data.len();

    // Fast pre-check before allocating/copying the buffer slice.
    {
      let state = self.lock_state();
      Self::check_can_enqueue_buffer(&state, data_len)?;
    }

    let owned = data.to_vec();

    let mut state = self.lock_state();
    Self::check_can_enqueue_buffer(&state, data_len)?;

    state.queued_buffer_bytes = state.queued_buffer_bytes.saturating_add(data_len);
    state.commands.push_back(StreamCommand::AddBuffer {
      name_bytes,
      is_dir,
      data: owned,
      explicit_dos_time,
    });
    self.ensure_worker_locked(&mut state)?;
    self.cv_worker.notify_one();
    Ok(())
  }

  fn check_can_enqueue_buffer(state: &StreamState, data_len: usize) -> napi::Result<()> {
    if state.finalized {
      return Err(Error::new(
        Status::InvalidArg,
        "Cannot add entry after finalize() has been called",
      ));
    }
    if state.aborted {
      return Err(Error::new(
        Status::GenericFailure,
        "Cannot add entry to an aborted ZipStreamWriter",
      ));
    }
    if let Some(ref err) = state.fatal_error {
      return Err(Error::new(Status::GenericFailure, err.clone()));
    }
    if state.commands.len() >= MAX_QUEUED_COMMANDS {
      return Err(Error::new(
        Status::GenericFailure,
        format!(
          "ZipStreamWriter command queue limit exceeded ({MAX_QUEUED_COMMANDS} pending entries)"
        ),
      ));
    }
    if state.queued_buffer_bytes > 0
      && state.queued_buffer_bytes.saturating_add(data_len) > MAX_QUEUED_BUFFER_BYTES
    {
      return Err(Error::new(
        Status::GenericFailure,
        format!(
          "ZipStreamWriter queued buffer limit exceeded ({MAX_QUEUED_BUFFER_BYTES} bytes)"
        ),
      ));
    }
    Ok(())
  }

  pub fn finalize(self: &Arc<Self>) -> napi::Result<()> {
    let mut state = self.lock_state();
    if state.aborted {
      return Ok(());
    }
    if let Some(ref err) = state.fatal_error {
      return Err(Error::new(Status::GenericFailure, err.clone()));
    }
    if state.finalized {
      return Err(Error::new(
        Status::InvalidArg,
        "finalize() has already been called",
      ));
    }
    state.finalized = true;
    state.commands.push_back(StreamCommand::Finalize);
    self.ensure_worker_locked(&mut state)?;
    self.cv_worker.notify_one();
    Ok(())
  }

  pub fn abort(&self) {
    {
      let mut state = self.lock_state();
      if !state.aborted {
        state.aborted = true;
        state.commands.clear();
        state.queued_buffer_bytes = 0;
        state.chunks.clear();
        state.partial = None;
        state.recycle_pool.clear();
        state.buffered_bytes = 0;
        self.cv_worker.notify_all();
        self.cv_consumer.notify_all();
      }
    }

    // Join outside `self.state` and `self.worker_handle` locks to avoid deadlocks.
    let handle = self.lock_worker_handle().take();
    if let Some(h) = handle {
      if h.thread().id() != thread::current().id() {
        let _ = h.join();
      }
    }
  }

  pub fn next_chunk(&self) -> napi::Result<Option<Vec<u8>>> {
    let mut state = self.lock_state();
    let my_ticket = state.next_ticket;
    state.next_ticket = state.next_ticket.wrapping_add(1);

    loop {
      if state.serving_ticket != my_ticket {
        state = match self.cv_consumer.wait(state) {
          Ok(g) => g,
          Err(p) => p.into_inner(),
        };
        continue;
      }

      if state.aborted {
        state.serving_ticket = state.serving_ticket.wrapping_add(1);
        self.cv_consumer.notify_all();
        return Ok(None);
      }

      if let Some((mut partial, offset)) = state.partial.take() {
        let remaining = partial.len().saturating_sub(offset);
        if remaining == 0 {
          drop(partial);
          continue;
        }
        state.buffered_bytes = state.buffered_bytes.saturating_sub(remaining);
        if offset > 0 {
          partial.drain(..offset);
        }
        state.serving_ticket = state.serving_ticket.wrapping_add(1);
        self.cv_worker.notify_one();
        self.cv_consumer.notify_all();
        return Ok(Some(partial));
      }

      if let Some(chunk) = state.chunks.pop_front() {
        state.buffered_bytes = state.buffered_bytes.saturating_sub(chunk.len());
        state.serving_ticket = state.serving_ticket.wrapping_add(1);
        self.cv_worker.notify_one();
        self.cv_consumer.notify_all();
        return Ok(Some(chunk));
      }

      if let Some(err) = state.fatal_error.clone() {
        state.serving_ticket = state.serving_ticket.wrapping_add(1);
        self.cv_consumer.notify_all();
        return Err(Error::new(Status::GenericFailure, err));
      }

      if state.eof {
        state.serving_ticket = state.serving_ticket.wrapping_add(1);
        self.cv_consumer.notify_all();
        return Ok(None);
      }

      state = match self.cv_consumer.wait(state) {
        Ok(g) => g,
        Err(p) => p.into_inner(),
      };
    }
  }

  pub fn next_chunk_into_read(&self, max_len: usize) -> napi::Result<Option<ChunkOutput>> {
    if max_len == 0 {
      return Err(Error::new(
        Status::InvalidArg,
        "Target buffer must not be empty",
      ));
    }

    let mut state = self.lock_state();
    let my_ticket = state.next_ticket;
    state.next_ticket = state.next_ticket.wrapping_add(1);

    loop {
      if state.serving_ticket != my_ticket {
        state = match self.cv_consumer.wait(state) {
          Ok(g) => g,
          Err(p) => p.into_inner(),
        };
        continue;
      }

      if state.aborted {
        state.serving_ticket = state.serving_ticket.wrapping_add(1);
        self.cv_consumer.notify_all();
        return Ok(None);
      }

      if let Some((buf, offset)) = state.partial.take() {
        let remaining = buf.len().saturating_sub(offset);
        if remaining == 0 {
          drop(buf);
          continue;
        }
        if max_len >= remaining {
          state.buffered_bytes = state.buffered_bytes.saturating_sub(remaining);
          state.serving_ticket = state.serving_ticket.wrapping_add(1);
          self.cv_worker.notify_one();
          self.cv_consumer.notify_all();
          return Ok(Some(ChunkOutput {
            buf,
            offset,
            len: remaining,
            recycle: true,
          }));
        }
        let end = offset.saturating_add(max_len);
        let out = buf[offset..end].to_vec();
        state.partial = Some((buf, end));
        state.buffered_bytes = state.buffered_bytes.saturating_sub(max_len);
        state.serving_ticket = state.serving_ticket.wrapping_add(1);
        self.cv_worker.notify_one();
        self.cv_consumer.notify_all();
        return Ok(Some(ChunkOutput {
          buf: out,
          offset: 0,
          len: max_len,
          recycle: false,
        }));
      }

      if let Some(chunk) = state.chunks.pop_front() {
        let chunk_len = chunk.len();
        if chunk_len == 0 {
          continue;
        }
        if max_len >= chunk_len {
          state.buffered_bytes = state.buffered_bytes.saturating_sub(chunk_len);
          state.serving_ticket = state.serving_ticket.wrapping_add(1);
          self.cv_worker.notify_one();
          self.cv_consumer.notify_all();
          return Ok(Some(ChunkOutput {
            buf: chunk,
            offset: 0,
            len: chunk_len,
            recycle: true,
          }));
        }
        let out = chunk[..max_len].to_vec();
        state.partial = Some((chunk, max_len));
        state.buffered_bytes = state.buffered_bytes.saturating_sub(max_len);
        state.serving_ticket = state.serving_ticket.wrapping_add(1);
        self.cv_worker.notify_one();
        self.cv_consumer.notify_all();
        return Ok(Some(ChunkOutput {
          buf: out,
          offset: 0,
          len: max_len,
          recycle: false,
        }));
      }

      if let Some(err) = state.fatal_error.clone() {
        state.serving_ticket = state.serving_ticket.wrapping_add(1);
        self.cv_consumer.notify_all();
        return Err(Error::new(Status::GenericFailure, err));
      }

      if state.eof {
        state.serving_ticket = state.serving_ticket.wrapping_add(1);
        self.cv_consumer.notify_all();
        return Ok(None);
      }

      state = match self.cv_consumer.wait(state) {
        Ok(g) => g,
        Err(p) => p.into_inner(),
      };
    }
  }

  fn take_buffer(&self, min_cap: usize) -> Vec<u8> {
    let recycled = {
      let mut state = self.lock_state();
      state.recycle_pool.pop()
    };
    match recycled {
      Some(mut buf) => {
        buf.clear();
        if buf.capacity() < min_cap {
          buf.reserve(min_cap - buf.capacity());
        }
        buf
      }
      None => Vec::with_capacity(min_cap),
    }
  }

  pub fn recycle_buffer(&self, mut buf: Vec<u8>) {
    let cap = buf.capacity();
    if cap == 0 || cap > self.max_recycled_buf_cap {
      return;
    }
    buf.clear();
    let mut state = self.lock_state();
    if state.aborted || state.recycle_pool.len() >= MAX_RECYCLED_CHUNKS {
      return;
    }
    state.recycle_pool.push(buf);
  }

  /// Push a chunk onto the bounded queue, blocking while backpressured.
  /// Returns `false` if the stream was aborted while waiting.
  fn push_chunk(&self, chunk: Vec<u8>) -> bool {
    if chunk.is_empty() {
      return !self.lock_state().aborted;
    }

    let len = chunk.len();
    let mut state = self.lock_state();
    while !state.aborted
      && !state.chunks.is_empty()
      && (state.buffered_bytes.saturating_add(len) > self.max_buffered_bytes
        || state.chunks.len() >= MAX_BUFFERED_CHUNKS)
    {
      state = match self.cv_worker.wait(state) {
        Ok(g) => g,
        Err(p) => p.into_inner(),
      };
    }

    if state.aborted {
      return false;
    }

    state.buffered_bytes = state.buffered_bytes.saturating_add(len);
    state.chunks.push_back(chunk);
    self.cv_consumer.notify_all();
    true
  }

  fn set_fatal_error(&self, message: String) {
    let mut state = self.lock_state();
    if state.fatal_error.is_none() {
      state.fatal_error = Some(message);
    }
    state.commands.clear();
    state.queued_buffer_bytes = 0;
    self.cv_consumer.notify_all();
  }

  fn set_eof(&self) {
    let mut state = self.lock_state();
    state.eof = true;
    self.cv_consumer.notify_all();
  }

  fn is_aborted(&self) -> bool {
    self.lock_state().aborted
  }
}

/// Sink that sends emitted bytes to the bounded chunk queue with coalescing.
struct StreamSink<'a> {
  shared: &'a StreamShared,
  offset: u64,
  pending: Vec<u8>,
  flush_threshold: usize,
  aborted: bool,
}

impl<'a> StreamSink<'a> {
  fn new(shared: &'a StreamShared) -> Self {
    let flush_threshold = shared.config.buffer_size;
    Self {
      shared,
      offset: 0,
      pending: shared.take_buffer(flush_threshold),
      flush_threshold,
      aborted: false,
    }
  }

  fn push_bytes(&mut self, data: &[u8]) -> io::Result<()> {
    if self.aborted {
      return Err(io::Error::new(io::ErrorKind::Interrupted, "aborted"));
    }
    if data.is_empty() {
      return Ok(());
    }

    self.offset = self.offset.saturating_add(data.len() as u64);

    let mut remaining = data;
    while !remaining.is_empty() {
      if self.pending.is_empty() && remaining.len() >= self.flush_threshold {
        let (head, tail) = remaining.split_at(self.flush_threshold);
        let mut buf = self.shared.take_buffer(self.flush_threshold);
        buf.extend_from_slice(head);
        if !self.shared.push_chunk(buf) {
          self.aborted = true;
          return Err(io::Error::new(io::ErrorKind::Interrupted, "aborted"));
        }
        remaining = tail;
      } else {
        if self.pending.len() >= self.flush_threshold {
          self.flush_pending()?;
        }
        let avail = self.flush_threshold.saturating_sub(self.pending.len());
        let take = remaining.len().min(avail);
        let (head, tail) = remaining.split_at(take);
        self.pending.extend_from_slice(head);
        remaining = tail;
        if self.pending.len() >= self.flush_threshold {
          self.flush_pending()?;
        }
      }
    }
    Ok(())
  }

  fn flush_pending(&mut self) -> io::Result<()> {
    if self.pending.is_empty() {
      return Ok(());
    }
    let replacement = self.shared.take_buffer(self.flush_threshold);
    let chunk = std::mem::replace(&mut self.pending, replacement);
    if !self.shared.push_chunk(chunk) {
      self.aborted = true;
      return Err(io::Error::new(io::ErrorKind::Interrupted, "aborted"));
    }
    Ok(())
  }
}

impl<'a> Write for StreamSink<'a> {
  fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
    self.push_bytes(buf)?;
    Ok(buf.len())
  }

  fn flush(&mut self) -> io::Result<()> {
    self.flush_pending()
  }
}

struct CountingSink<'a, 'b> {
  sink: &'a mut StreamSink<'b>,
  written: u64,
}

impl<'a, 'b> Write for CountingSink<'a, 'b> {
  fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
    let n = self.sink.write(buf)?;
    self.written = self.written.saturating_add(n as u64);
    Ok(n)
  }

  fn flush(&mut self) -> io::Result<()> {
    self.sink.flush()
  }
}

fn worker_loop(shared: Arc<StreamShared>) {
  let mut sink = StreamSink::new(&shared);
  let mut central_entries: Vec<CentralEntryMeta> = Vec::new();
  let mut read_buf = vec![0u8; shared.config.buffer_size];

  loop {
    let cmd = {
      let mut state = shared.lock_state();
      loop {
        if state.aborted {
          return;
        }
        if let Some(cmd) = state.commands.pop_front() {
          if let StreamCommand::AddBuffer { ref data, .. } = cmd {
            state.queued_buffer_bytes = state.queued_buffer_bytes.saturating_sub(data.len());
          }
          break cmd;
        }
        state = match shared.cv_worker.wait(state) {
          Ok(g) => g,
          Err(p) => p.into_inner(),
        };
      }
    };

    let result = match cmd {
      StreamCommand::AddFile {
        name,
        name_bytes,
        is_dir,
        path,
        explicit_dos_time,
      } => emit_file_entry(
        &shared,
        &mut sink,
        &mut central_entries,
        &mut read_buf,
        name,
        name_bytes,
        is_dir,
        path,
        explicit_dos_time,
      ),
      StreamCommand::AddBuffer {
        name_bytes,
        is_dir,
        data,
        explicit_dos_time,
      } => emit_buffer_entry(
        &shared,
        &mut sink,
        &mut central_entries,
        name_bytes,
        is_dir,
        data,
        explicit_dos_time,
      ),
      StreamCommand::Finalize => {
        let cd_offset = sink.offset;
        let (cd_bytes, _cd_size) =
          build_central_directory_bytes(&central_entries, cd_offset, shared.config.force_zip64);
        let res = sink.push_bytes(&cd_bytes).and_then(|()| sink.flush_pending());
        match res {
          Ok(()) => {
            shared.set_eof();
            return;
          }
          Err(err) => {
            if !sink.aborted && !shared.is_aborted() {
              shared.set_fatal_error(format!("Failed to finalize ZIP stream: {err}"));
            }
            return;
          }
        }
      }
    };

    if let Err(msg) = result {
      if sink.aborted || shared.is_aborted() {
        return;
      }
      shared.set_fatal_error(msg);
      return;
    }
  }
}

#[allow(clippy::too_many_arguments)]
fn emit_file_entry(
  shared: &StreamShared,
  sink: &mut StreamSink<'_>,
  central_entries: &mut Vec<CentralEntryMeta>,
  read_buf: &mut [u8],
  _name: String,
  name_bytes: Vec<u8>,
  is_dir: bool,
  path: PathBuf,
  explicit_dos_time: Option<u32>,
) -> Result<(), String> {
  if is_dir {
    let dos_time = match explicit_dos_time {
      Some(dt) => dt,
      None => match fs::metadata(&path) {
        Ok(m) => m
          .modified()
          .map(system_time_to_dos)
          .unwrap_or_else(|_| now_to_dos()),
        Err(err) => {
          if shared.config.skip_missing {
            return Ok(());
          }
          return Err(format!("Failed to stat directory \"{}\": {err}", path.display()));
        }
      },
    };
    return emit_dir_entry(shared, sink, central_entries, name_bytes, dos_time);
  }

  let mut file = match File::open(&path) {
    Ok(f) => f,
    Err(err) => {
      if shared.config.skip_missing {
        return Ok(());
      }
      return Err(format!("Failed to open \"{}\": {err}", path.display()));
    }
  };

  let meta = match file.metadata() {
    Ok(m) => m,
    Err(err) => {
      if shared.config.skip_missing {
        return Ok(());
      }
      return Err(format!("Failed to stat \"{}\": {err}", path.display()));
    }
  };

  // Reject/skip non-regular files (e.g. directories on Linux where open/metadata succeed
  // but read fails with EISDIR) before emitting any Local File Header bytes.
  if !meta.is_file() {
    if shared.config.skip_missing {
      return Ok(());
    }
    return Err(format!("Source \"{}\" is not a regular file", path.display()));
  }

  let dos_time = explicit_dos_time.unwrap_or_else(|| {
    meta
      .modified()
      .map(system_time_to_dos)
      .unwrap_or_else(|_| now_to_dos())
  });

  let method = shared.config.effective_method(false);
  let flags = FLAG_DATA_DESCRIPTOR | FLAG_UTF8;
  let zip64_lfh = needs_zip64_lfh_for_size(shared.config.force_zip64, meta.len(), method);
  let local_header_offset = sink.offset;

  let lfh = build_local_file_header(&name_bytes, method, flags, dos_time, 0, 0, 0, zip64_lfh)
    .map_err(|e| e.reason)?;
  sink
    .push_bytes(&lfh)
    .map_err(|e| format!("Failed to write local header: {e}"))?;

  let mut hasher = Hasher::new();
  let mut uncompressed_size: u64 = 0;

  let compressed_size = if method == METHOD_STORE {
    loop {
      if shared.is_aborted() {
        return Ok(());
      }
      let n = file
        .read(read_buf)
        .map_err(|e| format!("Failed to read \"{}\": {e}", path.display()))?;
      if n == 0 {
        break;
      }
      let chunk = &read_buf[..n];
      hasher.update(chunk);
      sink
        .push_bytes(chunk)
        .map_err(|e| format!("Failed to emit chunk: {e}"))?;
      uncompressed_size = uncompressed_size.saturating_add(n as u64);
    }
    uncompressed_size
  } else {
    let counting = CountingSink { sink, written: 0 };
    let mut encoder = DeflateEncoder::new(counting, Compression::new(shared.config.level));
    loop {
      if shared.is_aborted() {
        return Ok(());
      }
      let n = file
        .read(read_buf)
        .map_err(|e| format!("Failed to read \"{}\": {e}", path.display()))?;
      if n == 0 {
        break;
      }
      let chunk = &read_buf[..n];
      hasher.update(chunk);
      encoder
        .write_all(chunk)
        .map_err(|e| format!("Failed to compress \"{}\": {e}", path.display()))?;
      uncompressed_size = uncompressed_size.saturating_add(n as u64);
    }
    let finished = encoder
      .finish()
      .map_err(|e| format!("Failed to finalize deflate stream: {e}"))?;
    finished.written
  };

  if !zip64_lfh && (uncompressed_size >= ZIP64_U32_LIMIT || compressed_size >= ZIP64_U32_LIMIT) {
    return Err(
      "Streamed entry exceeded 4 GiB without ZIP64 header reservation; retry with forceZip64"
        .to_owned(),
    );
  }

  let crc32 = hasher.finalize();
  let dd = build_data_descriptor(crc32, compressed_size, uncompressed_size, zip64_lfh);
  sink
    .push_bytes(&dd)
    .map_err(|e| format!("Failed to write data descriptor: {e}"))?;

  central_entries.push(CentralEntryMeta {
    name_bytes,
    is_dir: false,
    method,
    flags,
    dos_time,
    crc32,
    compressed_size,
    uncompressed_size,
    local_header_offset,
    used_zip64_in_lfh: zip64_lfh,
  });
  Ok(())
}

fn emit_buffer_entry(
  shared: &StreamShared,
  sink: &mut StreamSink<'_>,
  central_entries: &mut Vec<CentralEntryMeta>,
  name_bytes: Vec<u8>,
  is_dir: bool,
  data: Vec<u8>,
  explicit_dos_time: Option<u32>,
) -> Result<(), String> {
  let bytes: &[u8] = &data;
  let dos_time = explicit_dos_time.unwrap_or_else(now_to_dos);
  if is_dir {
    return emit_dir_entry(shared, sink, central_entries, name_bytes, dos_time);
  }

  let method = shared.config.effective_method(false);
  let flags = FLAG_DATA_DESCRIPTOR | FLAG_UTF8;
  let zip64_lfh = needs_zip64_lfh_for_size(shared.config.force_zip64, bytes.len() as u64, method);
  let local_header_offset = sink.offset;

  let lfh = build_local_file_header(&name_bytes, method, flags, dos_time, 0, 0, 0, zip64_lfh)
    .map_err(|e| e.reason)?;
  sink
    .push_bytes(&lfh)
    .map_err(|e| format!("Failed to write local header: {e}"))?;

  let mut hasher = Hasher::new();
  hasher.update(bytes);
  let crc32 = hasher.finalize();
  let uncompressed_size = bytes.len() as u64;

  let compressed_size = if method == METHOD_STORE {
    sink
      .push_bytes(bytes)
      .map_err(|e| format!("Failed to emit buffer chunk: {e}"))?;
    uncompressed_size
  } else {
    let counting = CountingSink { sink, written: 0 };
    let mut encoder = DeflateEncoder::new(counting, Compression::new(shared.config.level));
    for part in bytes.chunks(shared.config.buffer_size) {
      if shared.is_aborted() {
        return Ok(());
      }
      encoder
        .write_all(part)
        .map_err(|e| format!("Failed to compress buffer entry: {e}"))?;
    }
    let finished = encoder
      .finish()
      .map_err(|e| format!("Failed to finalize deflate stream: {e}"))?;
    finished.written
  };

  if !zip64_lfh && (uncompressed_size >= ZIP64_U32_LIMIT || compressed_size >= ZIP64_U32_LIMIT) {
    return Err(
      "Streamed buffer exceeded 4 GiB without ZIP64 header reservation; retry with forceZip64"
        .to_owned(),
    );
  }

  let dd = build_data_descriptor(crc32, compressed_size, uncompressed_size, zip64_lfh);
  sink
    .push_bytes(&dd)
    .map_err(|e| format!("Failed to write data descriptor: {e}"))?;

  central_entries.push(CentralEntryMeta {
    name_bytes,
    is_dir: false,
    method,
    flags,
    dos_time,
    crc32,
    compressed_size,
    uncompressed_size,
    local_header_offset,
    used_zip64_in_lfh: zip64_lfh,
  });
  Ok(())
}

fn emit_dir_entry(
  shared: &StreamShared,
  sink: &mut StreamSink<'_>,
  central_entries: &mut Vec<CentralEntryMeta>,
  name_bytes: Vec<u8>,
  dos_time: u32,
) -> Result<(), String> {
  let flags = FLAG_DATA_DESCRIPTOR | FLAG_UTF8;
  let zip64_lfh = shared.config.force_zip64;
  let local_header_offset = sink.offset;

  let lfh = build_local_file_header(&name_bytes, METHOD_STORE, flags, dos_time, 0, 0, 0, zip64_lfh)
    .map_err(|e| e.reason)?;
  sink
    .push_bytes(&lfh)
    .map_err(|e| format!("Failed to write directory header: {e}"))?;

  let dd = build_data_descriptor(0, 0, 0, zip64_lfh);
  sink
    .push_bytes(&dd)
    .map_err(|e| format!("Failed to write directory data descriptor: {e}"))?;

  central_entries.push(CentralEntryMeta {
    name_bytes,
    is_dir: true,
    method: METHOD_STORE,
    flags,
    dos_time,
    crc32: 0,
    compressed_size: 0,
    uncompressed_size: 0,
    local_header_offset,
    used_zip64_in_lfh: zip64_lfh,
  });
  Ok(())
}
