//! One whole frame of a recording, taken from the device's records as the picture it shows.

use crate::Result;
use r1_funcore::domain::recording::{Decoder, Kind, Records, StartBody};

// The stream of the recording that was asked for, and its picture once the first frame has come whole.
pub(super) struct Still {
    begins_us: u64,
    records: Records,
    picture: Option<(StartBody, Decoder)>,
}

impl Still {
    pub(super) fn new(begins_us: u64) -> Still {
        Still { begins_us, records: Records::default(), picture: None }
    }

    // Takes more of the stream; true once the first whole frame has come. The first frame after a start is whole, so its blocks make the whole screen.
    pub(super) fn take(&mut self, bytes: &[u8]) -> Result<bool> {
        self.records.push(bytes);
        while let Some((head, body)) = self.records.take() {
            match (head.kind, &mut self.picture) {
                (Kind::Start, None) if head.time_us == self.begins_us => {
                    let started = StartBody::read(&body).ok_or("the device's start tells no size or rate")?;
                    let picture = Decoder::new(started.width, started.height).ok_or("a start of no size")?;
                    self.picture = Some((started, picture));
                }
                (Kind::Frame, Some((_, picture))) => {
                    picture.apply(&body).map_err(|_| "the device sent a malformed frame")?;
                    return Ok(true);
                }
                _ => {}
            }
        }
        Ok(false)
    }

    // The screen's size and the picture it shows.
    pub(super) fn picture(&self) -> Option<(&StartBody, &[u8])> {
        self.picture.as_ref().map(|(started, picture)| (started, picture.planes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use r1_funcore::base::pixel::PixelFormat;
    use r1_funcore::domain::recording::Encoder;

    const SIDE: usize = 16;

    // The pictures written, each as its first luma sample.
    fn lumas(planes: &[u8]) -> Vec<u8> {
        planes.chunks(SIDE * SIDE * 3 / 2).map(|picture| picture[0]).collect()
    }

    #[test]
    fn first_whole_frame() {
        let mut encoder = Encoder::new(SIDE, SIDE, PixelFormat::XRGB8888).unwrap();
        let (black, white) = (vec![0u32; SIDE * SIDE], vec![0x00FF_FFFFu32; SIDE * SIDE]);
        let mut stream = encoder.start(100).to_vec();
        stream.extend_from_slice(encoder.frame(&white, SIDE, 150, 0).unwrap());
        stream.extend_from_slice(encoder.end(160, 0));
        stream.extend_from_slice(encoder.start(1_000));
        stream.extend_from_slice(encoder.frame(&black, SIDE, 1_000_000, 0).unwrap());
        stream.extend_from_slice(encoder.frame(&white, SIDE, 1_000_000 + 16_667, 0).unwrap());
        stream.extend_from_slice(encoder.end(1_000_000 + 2 * 16_667, 0));
        let mut still = Still::new(1_000);
        let (first, rest) = stream.split_at(stream.len() / 2);
        assert!(!still.take(first).unwrap());
        assert!(still.take(rest).unwrap(), "the first frame after the start asked for");
        let (started, planes) = still.picture().unwrap();
        assert_eq!(*started, StartBody { width: SIDE, height: SIDE, rate: 60 });
        assert_eq!(lumas(planes), [16], "the earlier recording left out, and the frame after the first not waited for");
    }

    #[test]
    fn frame_before_start_ignored() {
        let mut encoder = Encoder::new(SIDE, SIDE, PixelFormat::XRGB8888).unwrap();
        let mut stream = encoder.start(900).to_vec();
        stream.extend_from_slice(encoder.frame(&[0x00FF_FFFF; SIDE * SIDE], SIDE, 950, 0).unwrap());
        stream.extend_from_slice(encoder.start(1_000));
        let mut still = Still::new(1_000);
        assert!(!still.take(&stream).unwrap(), "a frame of an earlier recording is no picture for this one");
        let (_, planes) = still.picture().unwrap();
        assert_eq!(lumas(planes), [16], "the picture stays black until the first frame of this recording");
    }
}
