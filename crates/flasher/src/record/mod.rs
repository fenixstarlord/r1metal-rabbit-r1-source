//! `r1 record` and `r1 shot`: a running device's screen read over USB, recorded into an H.264 MP4 until Ctrl-C, or one whole frame saved as a PNG.

mod ffmpeg;
mod still;
mod video;

use crate::link::console::Console;
use crate::link::{Choice, frames};
use crate::{Result, interrupt, remote};
use ffmpeg::Ffmpeg;
use nusb::DeviceInfo;
use nusb::transfer::TransferError;
use r1_funcore::domain::console::answer::parse_record_answer;
use r1_funcore::domain::console::command::Command;
use r1_funcore::domain::console::wire::ReplyLine;
use r1_funcore::domain::recording::StartBody;
use std::path::Path;
use std::sync::mpsc;
use still::Still;
use video::Video;

// What the main thread hears of: a piece of the stream or how its reading ended, and a Ctrl-C.
enum Heard {
    Read(std::result::Result<Vec<u8>, TransferError>),
    Interrupt,
}

// A recording under way: the device, what its frames come as, the sender for a word of `r1`'s own in the same channel, and the start that `record on` answered with.
struct Stream<M> {
    info: DeviceInfo,
    heard: mpsc::Receiver<M>,
    tell: mpsc::Sender<M>,
    begins_us: u64,
}

// Tells the device to end its recording, in the time a running r1metal has to answer.
fn end(info: &DeviceInfo) -> Result<()> {
    Console::ask_at_once(info, &Command::Record(false), |_| {})
}

// Starts the chosen device's recording and reads its frames into a channel, each piece as `to_heard` makes it; a start the device refused or left without a time is ended before it is returned.
fn start<M: Send + 'static>(
    choice: &Choice,
    to_heard: impl Fn(std::result::Result<Vec<u8>, TransferError>) -> M + Send + 'static,
) -> Result<Stream<M>> {
    let info = remote::running_device(choice)?;
    if !frames::offered(&info) {
        return Err("the firmware this R1 runs has no frames function: flash one that has".into());
    }
    let (tell, heard) = mpsc::channel();
    let reading = tell.clone();
    frames::read(&info, move |piece| reading.send(to_heard(piece)).is_ok())?;
    let mut begins_us = None;
    // The console is let go once the recording runs, so that whatever steers the device meanwhile can have it.
    let asked = Console::open(&info)?.run(&Command::Record(true), |line| {
        if let ReplyLine::Data(at) = line {
            begins_us = parse_record_answer(at);
        }
    });
    let begins_us = match (asked, begins_us) {
        (Ok(()), Some(begins_us)) => begins_us,
        (Ok(()), None) => {
            let _ = end(&info);
            return Err("the device did not say when its recording begins".into());
        }
        (Err(e), _) => {
            let _ = end(&info);
            return Err(e);
        }
    };
    Ok(Stream { info, heard, tell, begins_us })
}

/// Records the chosen device's screen into `out` until Ctrl-C, and once more Ctrl-C if the device's last frames are not to be waited for.
pub fn record(choice: &Choice, out: &Path) -> Result<()> {
    let Stream { info, heard, tell, begins_us } = start(choice, Heard::Read)?;
    let mut video = Video::new(begins_us, |started: &StartBody| Ffmpeg::open(started, out));
    let taken = interrupt::take(move || {
        let _ = tell.send(Heard::Interrupt);
    })?;
    eprintln!("recording into {}: Ctrl-C ends it", out.display());
    let mut asked_to_end = false;
    let mut follow = || -> Result<bool> {
        loop {
            match heard.recv()? {
                Heard::Read(Ok(bytes)) => {
                    if video.take(&bytes)? {
                        return Ok(true);
                    }
                }
                Heard::Read(Err(e)) => {
                    eprintln!("r1: the device's frames stopped: {e}");
                    return Ok(false);
                }
                Heard::Interrupt if asked_to_end => return Ok(false),
                Heard::Interrupt => {
                    if let Err(e) = end(&info) {
                        eprintln!("r1: the device is not told to end its recording: {e}");
                        return Ok(false);
                    }
                    asked_to_end = true;
                    eprintln!("ending once the device has sent its last frames; Ctrl-C again ends at once");
                }
            }
        }
    };
    let followed = follow();
    // From here on a Ctrl-C ends `r1` at once; ffmpeg, which it does not end, writes what came all the same.
    let given_back = taken.give_back();
    // However it ended, the device is told to stop recording, and ffmpeg writes what came.
    if !asked_to_end {
        let _ = end(&info);
    }
    if !matches!(followed, Ok(true)) {
        video.cut()?;
    }
    let written = video.pictures.take().map(Ffmpeg::finish).transpose()?;
    followed?;
    given_back?;
    written.ok_or("no frame came from the device, and no video was written")?;
    eprintln!("{}", video.told(out));
    Ok(())
}

/// Saves one whole frame of the chosen device's screen into `out` as a PNG.
pub fn shot(choice: &Choice, out: &Path) -> Result<()> {
    let Stream { info, heard, begins_us, .. } = start(choice, |piece| piece)?;
    let mut still = Still::new(begins_us);
    let taken = (|| -> Result<()> {
        loop {
            match heard.recv()? {
                Ok(bytes) => {
                    if still.take(&bytes)? {
                        return Ok(());
                    }
                }
                Err(e) => return Err(format!("the device's frames stopped: {e}").into()),
            }
        }
    })();
    // However it ended, the device is told to stop recording.
    let _ = end(&info);
    taken?;
    let (started, planes) = still.picture().ok_or("no whole frame came from the device")?;
    ffmpeg::png(started, planes, out)?;
    eprintln!("{}: {}x{} PNG saved", out.display(), started.width, started.height);
    Ok(())
}
