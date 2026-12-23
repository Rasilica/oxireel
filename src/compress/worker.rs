//! nanocodec encoders are not Send. Construct and retain each one on its
//! worker, sharing only the input and returning one packet per frame.
use super::codec_error;
use nanocodec::{Encoder, EncoderConfig, RawFrame, hevc::HevcBackend};
use std::{
    io,
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread::{self, JoinHandle},
};

pub(super) struct FrameEncoder(Encoder<HevcBackend>);

impl FrameEncoder {
    pub(super) fn new(config: EncoderConfig) -> io::Result<Self> {
        Ok(Self(Encoder::new(config).map_err(codec_error)?))
    }

    pub(super) fn encode(&mut self, data: &[u8]) -> io::Result<Vec<u8>> {
        let config = self.0.config();
        let raw = RawFrame::packed_i420(data, config.width, config.height).map_err(codec_error)?;
        let packet = self.0.encode_raw(&raw).map_err(codec_error)?.data;
        if packet.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing HEVC access unit",
            ));
        }
        Ok(packet)
    }
}

pub(super) struct Worker {
    input: Option<SyncSender<Vec<u8>>>,
    output: Receiver<Vec<u8>>,
    handle: Option<JoinHandle<io::Result<()>>>,
}

impl Worker {
    pub(super) fn spawn(
        config: EncoderConfig,
        input_capacity: usize,
        result_capacity: usize,
    ) -> io::Result<Self> {
        let (input, frames) = sync_channel::<Vec<u8>>(input_capacity);
        let (results, output) = sync_channel(result_capacity);
        let handle = thread::Builder::new().spawn(move || {
            let mut encoder = FrameEncoder::new(config)?;
            for frame in frames {
                let result = encoder.encode(&frame)?;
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

    pub(super) fn send(&mut self, data: Vec<u8>) -> io::Result<()> {
        let input = self
            .input
            .as_ref()
            .ok_or_else(|| io::Error::other("encoding worker closed"))?;
        if input.send(data).is_err() {
            return Err(self.failure());
        }
        Ok(())
    }

    pub(super) fn receive(&mut self) -> io::Result<Vec<u8>> {
        self.output.recv().map_err(|_| self.failure())
    }

    fn failure(&mut self) -> io::Error {
        match self.handle.take().map(JoinHandle::join) {
            Some(Ok(Err(error))) => error,
            Some(Err(_)) => io::Error::other("encoding worker panicked"),
            _ => io::Error::other("encoding worker disconnected"),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.input.take();
        if let Some(handle) = self.handle.take() {
            // The caller may already be unwinding another error.
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::lean, *};
    use nanocodec::FrameRate;

    fn worker() -> Worker {
        let fps = FrameRate { num: 25, den: 1 };
        let config = lean::config((64, 64), fps, 28, Default::default()).unwrap();
        Worker::spawn(config, 1, 2).unwrap()
    }

    #[test]
    fn worker_returns_the_encoding_error() {
        let mut worker = worker();
        worker.send(vec![0; 8]).unwrap();
        assert!(worker.receive().is_err());
    }

    #[test]
    fn shutdown_joins_with_unread_packets() {
        let mut worker = worker();
        for _ in 0..2 {
            worker.send(vec![90; 64 * 64 * 3 / 2]).unwrap();
        }
        drop(worker);
    }
}
