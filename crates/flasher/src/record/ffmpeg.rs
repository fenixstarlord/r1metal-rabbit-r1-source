//! ffmpeg, which encodes the pictures of a recording into an H.264 MP4, or writes one of them as a PNG.

use crate::Result;
use r1_funcore::domain::recording::StartBody;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command as Program, Stdio};

// The program that reads the pictures, and how they are laid out and coloured: I420 in BT.709's limited range, as the device sends them.
const FFMPEG: &str = "ffmpeg";
const PICTURES: &str = "yuv420p";
const RANGE: &str = "tv";
const COLOURS: &str = "bt709";
// The PNG's pixels: RGB at full range, which ffmpeg makes from the pictures' limited-range I420.
const PNG_PIXELS: &str = "rgb24";
// How ffmpeg is told the pictures it reads and the video it writes are coloured.
const TAGGED: [&str; 8] =
    ["-color_range", RANGE, "-colorspace", COLOURS, "-color_primaries", COLOURS, "-color_trc", COLOURS];

// The options that tell ffmpeg what the device's pictures are: raw I420 at the screen's size and rate, BT.709's limited range.
fn reading(started: &StartBody) -> Vec<String> {
    let size = format!("{}x{}", started.width, started.height);
    let rate = started.rate.to_string();
    let mut args = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        PICTURES,
        "-video_size",
        &size,
        "-framerate",
        &rate,
    ]
    .map(str::to_owned)
    .to_vec();
    args.extend(TAGGED.map(str::to_owned));
    args
}

// What ffmpeg is told to write one PNG of a picture: the same input, its first frame alone, as RGB.
fn png_arguments(started: &StartBody, out: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = reading(started).into_iter().map(OsString::from).collect();
    args.extend(["-i", "pipe:0", "-frames:v", "1", "-pix_fmt", PNG_PIXELS].map(OsString::from));
    args.push("-y".into());
    args.push(out.into());
    args
}

// Writes one picture of the screen as a PNG; ffmpeg converts the raw I420 to RGB.
pub(super) fn png(started: &StartBody, planes: &[u8], out: &Path) -> Result<()> {
    let mut child = Program::new(FFMPEG)
        .args(png_arguments(started, out))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| format!("{FFMPEG}, which writes the PNG: {e}"))?;
    let mut input = child.stdin.take().ok_or_else(|| io::Error::other("ffmpeg without its input"))?;
    input.write_all(planes)?;
    drop(input);
    let status = child.wait()?;
    if !status.success() {
        return Err(format!("{FFMPEG} ended with {status}").into());
    }
    Ok(())
}

// ffmpeg, encoding the pictures it is given into the video's file; in a process group of its own, so that a Ctrl-C meant for `r1` does not end it.
pub(super) struct Ffmpeg {
    child: Child,
    input: ChildStdin,
}

impl Ffmpeg {
    pub(super) fn open(started: &StartBody, out: &Path) -> io::Result<Ffmpeg> {
        let mut program = Program::new(FFMPEG);
        program.args(reading(started));
        program.args(["-i", "pipe:0", "-c:v", "libx264", "-pix_fmt", PICTURES]);
        program.args(TAGGED);
        let mut child = program
            .args(["-movflags", "+faststart", "-y"])
            .arg(out)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("{FFMPEG}, which encodes the video: {e}")))?;
        let input = child.stdin.take().ok_or_else(|| io::Error::other("ffmpeg without its input"))?;
        Ok(Ffmpeg { child, input })
    }

    // Ends the input and waits until ffmpeg has written the file.
    pub(super) fn finish(self) -> Result<()> {
        let Ffmpeg { mut child, input } = self;
        drop(input);
        let status = child.wait()?;
        if !status.success() {
            return Err(format!("{FFMPEG} ended with {status}").into());
        }
        Ok(())
    }
}

impl Write for Ffmpeg {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.input.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.input.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::super::video::Video;
    use super::*;
    use r1_funcore::base::pixel::PixelFormat;
    use r1_funcore::domain::recording::{Decoder, Encoder, Records};

    const SIDE: usize = 16;

    #[test]
    fn png_command_line() {
        let started = StartBody { width: 720, height: 1280, rate: 60 };
        let told: Vec<String> = png_arguments(&started, Path::new("screen.png"))
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let wanted: Vec<String> = [
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            "-video_size",
            "720x1280",
            "-framerate",
            "60",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-i",
            "pipe:0",
            "-frames:v",
            "1",
            "-pix_fmt",
            "rgb24",
            "-y",
            "screen.png",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(told, wanted, "the screen's size and rate, BT.709's limited range, one frame, RGB and the path");
    }

    #[test]
    #[ignore = "has the host's ffmpeg write a PNG and decode it again"]
    fn ffmpeg_writes_png() {
        const RED: u32 = 0x00FF_0000;
        let out = std::env::temp_dir().join(format!("r1-shot-{}.png", std::process::id()));
        let mut encoder = Encoder::new(SIDE, SIDE, PixelFormat::XRGB8888).unwrap();
        let mut picture = Decoder::new(SIDE, SIDE).unwrap();
        let mut records = Records::default();
        records.push(encoder.frame(&[RED; SIDE * SIDE], SIDE, 1_000_000, 0).unwrap());
        picture.apply(&records.take().unwrap().1).unwrap();
        let started = StartBody { width: SIDE, height: SIDE, rate: 60 };
        png(&started, picture.planes(), &out).unwrap();
        let decoded = Program::new(FFMPEG)
            .args(["-v", "error", "-i"])
            .arg(&out)
            .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
            .output()
            .unwrap();
        std::fs::remove_file(&out).unwrap();
        // A half level of rounding in luma and both differences comes back through BT.709's inverse as at most two levels.
        let near = |got: u8, wanted: u8| got.abs_diff(wanted) <= 2;
        let middle = &decoded.stdout[(SIDE / 2 * SIDE + SIDE / 2) * 3..][..3];
        assert!(near(middle[0], 255) && near(middle[1], 0) && near(middle[2], 0), "red decoded as {middle:?}");
    }

    #[test]
    #[ignore = "has the host's ffmpeg encode a recording and ffprobe read the file"]
    fn ffmpeg_encodes_recording() {
        const RED: u32 = 0x00FF_0000;
        let out = std::env::temp_dir().join(format!("r1-record-{}.mp4", std::process::id()));
        let mut encoder = Encoder::new(SIDE, SIDE, PixelFormat::XRGB8888).unwrap();
        let mut stream = encoder.start(1).to_vec();
        stream.extend_from_slice(encoder.frame(&[RED; SIDE * SIDE], SIDE, 1_000_000, 0).unwrap());
        stream.extend_from_slice(encoder.end(2_000_000, 0));
        let mut video = Video::new(1, |started: &StartBody| Ffmpeg::open(started, &out));
        assert!(video.take(&stream).unwrap());
        video.pictures.take().unwrap().finish().unwrap();
        let probed = Program::new("ffprobe")
            .args(["-v", "error", "-show_entries"])
            .arg("stream=codec_name,width,height,r_frame_rate,nb_frames,pix_fmt,color_range,color_space,color_transfer,color_primaries")
            .args(["-of", "default=noprint_wrappers=1"])
            .arg(&out)
            .output()
            .unwrap();
        let told = String::from_utf8(probed.stdout).unwrap();
        for fact in [
            "codec_name=h264",
            "width=16",
            "height=16",
            "r_frame_rate=60/1",
            "nb_frames=60",
            "pix_fmt=yuv420p",
            "color_range=tv",
            "color_space=bt709",
            "color_transfer=bt709",
            "color_primaries=bt709",
        ] {
            assert!(told.lines().any(|line| line == fact), "{fact} in\n{told}");
        }
        let decoded = Program::new(FFMPEG)
            .args(["-v", "error", "-i"])
            .arg(&out)
            .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
            .output()
            .unwrap();
        std::fs::remove_file(&out).unwrap();
        // A half level of rounding in luma and both differences comes back through BT.709's inverse as at most two levels.
        let near = |got: u8, wanted: u8| got.abs_diff(wanted) <= 2;
        let middle = &decoded.stdout[(SIDE / 2 * SIDE + SIDE / 2) * 3..][..3];
        assert!(near(middle[0], 255) && near(middle[1], 0) && near(middle[2], 0), "red decoded as {middle:?}");
    }
}
