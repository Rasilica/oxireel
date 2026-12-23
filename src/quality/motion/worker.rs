//! nanocodec encoders are not Send. Construct and retain each one on its
//! worker, sharing only the immutable input and returning one result per frame.
use super::{FrameResult, MotionEncoder};
use nanocodec::EncoderConfig;
use std::{
    io,
    sync::{
        Arc,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
};

type Frame = Arc<Vec<u8>>;

pub(super) struct Worker<R = FrameResult> {
    input: Option<SyncSender<Frame>>,
    output: Receiver<R>,
    handle: Option<JoinHandle<io::Result<()>>>,
}

impl Worker {
    #[cfg(test)]
    pub(super) fn new(config: EncoderConfig) -> io::Result<Self> {
        Self::with_codec(config, false)
    }

    pub(super) fn with_codec(config: EncoderConfig, hevc: bool) -> io::Result<Self> {
        Self::spawn(config, hevc, MotionEncoder::evaluate)
    }
}

impl<R: Send + 'static> Worker<R> {
    pub(super) fn spawn(
        config: EncoderConfig,
        hevc: bool,
        encode: fn(&mut MotionEncoder, &[u8]) -> io::Result<R>,
    ) -> io::Result<Self> {
        Self::spawn_buffered(config, hevc, encode, 1, 2)
    }

    pub(super) fn spawn_buffered(
        config: EncoderConfig,
        hevc: bool,
        encode: fn(&mut MotionEncoder, &[u8]) -> io::Result<R>,
        input_capacity: usize,
        result_capacity: usize,
    ) -> io::Result<Self> {
        let (input, frames) = sync_channel::<Frame>(input_capacity);
        let (results, output) = sync_channel(result_capacity);
        let handle = thread::Builder::new().spawn(move || {
            let mut encoder = MotionEncoder::new(config, hevc)?;
            for frame in frames {
                let result = encode(&mut encoder, &frame)?;
                // A received result releases its input from the parallel budget.
                drop(frame);
                if results.send(result).is_err() {
                    break;
                }
            }
            Ok(())
        })?;
        Ok(Self {
            input: Some(input),
            output,
            handle: Some(handle),
        })
    }

    pub(super) fn send(&mut self, data: &Frame) -> io::Result<()> {
        let input = self
            .input
            .as_ref()
            .ok_or_else(|| io::Error::other("motion worker closed"))?;
        if input.send(Arc::clone(data)).is_err() {
            return Err(self.failure());
        }
        Ok(())
    }

    pub(super) fn receive(&mut self) -> io::Result<R> {
        self.output.recv().map_err(|_| self.failure())
    }

    fn failure(&mut self) -> io::Error {
        match self.handle.take().map(JoinHandle::join) {
            Some(Ok(Err(error))) => error,
            Some(Err(_)) => io::Error::other("motion worker panicked"),
            _ => io::Error::other("motion worker disconnected"),
        }
    }
}

impl<R> Drop for Worker<R> {
    fn drop(&mut self) {
        self.input.take();
        if let Some(handle) = self.handle.take() {
            // The caller may already be unwinding another candidate's error.
            let _ = handle.join();
        }
    }
}
