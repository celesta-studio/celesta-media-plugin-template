//! The YUV4MPEG2 (`.y4m`) file format: one header line, then for each frame
//! a `FRAME` line and the frame's planes, uncompressed.
//!
//! ```text
//! YUV4MPEG2 W640 H360 F30:1 Ip A1:1 C420mpeg2 XCOLORRANGE=LIMITED\n
//! FRAME\n  <Y plane: W x H bytes> <U plane> <V plane>   (U, V: ceil(W/2) x ceil(H/2) bytes)
//! FRAME\n  ...
//! ```
//!
//! This module knows the file and nothing of Celesta: replace it with your
//! own format's reader and writer (or a library's bindings).

use celesta_composition::Rational;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// What every YUV4MPEG2 file starts with.
const MAGIC: &[u8] = b"YUV4MPEG2 ";

/// The longest header line read, a guard against a file that is not one.
const MAX_HEADER: u64 = 4096;

/// What went wrong reading a file.
#[derive(Debug)]
pub enum Error {
    /// The file does not start as a YUV4MPEG2 file does: another decoder
    /// may read it.
    NotY4m,
    /// It is a YUV4MPEG2 file this module cannot read, or a broken one.
    Invalid(String),
    Io(io::Error),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// A file's stream: its size, frame rate, and the range its samples use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub width: u32,
    pub height: u32,
    pub frame_rate: Rational,
    /// `XCOLORRANGE=FULL`; limited (16-235) otherwise.
    pub full_range: bool,
}

impl Header {
    /// The bytes of one frame's planes: Y, then U and V at half the width
    /// and height, rounded up.
    pub fn frame_bytes(&self) -> usize {
        let (width, height) = (self.width as usize, self.height as usize);
        width * height + 2 * width.div_ceil(2) * height.div_ceil(2)
    }

    /// The header line, with its newline. `tag_range` writes the
    /// `XCOLORRANGE` extension, which FFmpeg reads.
    pub fn line(&self, tag_range: bool) -> String {
        let range = match (tag_range, self.full_range) {
            (false, _) => "",
            (true, false) => " XCOLORRANGE=LIMITED",
            (true, true) => " XCOLORRANGE=FULL",
        };
        // C420mpeg2: 4:2:0 with chroma sited left, as Celesta's yuv420p is.
        format!(
            "YUV4MPEG2 W{} H{} F{}:{} Ip A1:1 C420mpeg2{range}\n",
            self.width, self.height, self.frame_rate.numerator, self.frame_rate.denominator
        )
    }

    /// The header line's parameters, after the magic and without the
    /// newline.
    fn parse(parameters: &str) -> Result<Self, Error> {
        let invalid = |message: String| Error::Invalid(message);
        let (mut width, mut height, mut frame_rate) = (None, None, None);
        let mut full_range = false;
        for parameter in parameters.split(' ').filter(|part| !part.is_empty()) {
            let (tag, value) = parameter.split_at(1);
            match tag {
                "W" => width = value.parse::<u32>().ok().filter(|&width| width > 0),
                "H" => height = value.parse::<u32>().ok().filter(|&height| height > 0),
                "F" => {
                    frame_rate = value
                        .split_once(':')
                        .and_then(|(n, d)| Some(Rational::new(n.parse().ok()?, d.parse().ok()?)))
                        .filter(|rate| rate.is_valid())
                }
                // Progressive only.
                "I" if !matches!(value, "p" | "?") => {
                    return Err(invalid(format!("interlaced video (I{value}) is not read")));
                }
                // 4:2:0 only; the siting variants are read alike.
                "C" if !value.starts_with("420") => {
                    return Err(invalid(format!("C{value} is not read, only 4:2:0")));
                }
                "X" => match value {
                    "COLORRANGE=FULL" => full_range = true,
                    "COLORRANGE=LIMITED" => full_range = false,
                    _ => {}
                },
                // The aspect ratio, comments, and anything newer.
                _ => {}
            }
        }
        match (width, height, frame_rate) {
            (Some(width), Some(height), Some(frame_rate)) => Ok(Self {
                width,
                height,
                frame_rate,
                full_range,
            }),
            _ => Err(invalid(
                "the header needs a size (W, H) and a frame rate (F)".to_owned(),
            )),
        }
    }
}

/// An open file: its header, and where each frame's planes start.
pub struct Reader {
    pub header: Header,
    frames: Vec<u64>,
    file: BufReader<File>,
}

impl Reader {
    pub fn open(path: &Path) -> Result<Self, Error> {
        let mut file = BufReader::new(File::open(path)?);
        let mut line = Vec::new();
        (&mut file).take(MAX_HEADER).read_until(b'\n', &mut line)?;
        let Some(parameters) = line.strip_prefix(MAGIC) else {
            return Err(Error::NotY4m);
        };
        let Some(parameters) = parameters.strip_suffix(b"\n") else {
            return Err(Error::Invalid("the header line does not end".to_owned()));
        };
        let header = Header::parse(&String::from_utf8_lossy(parameters))?;
        let frames = index(&mut file, line.len() as u64, header.frame_bytes() as u64)?;
        Ok(Self {
            header,
            frames,
            file,
        })
    }

    /// How many whole frames the file holds.
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Frame `index`'s planes.
    pub fn read_frame(&mut self, index: usize) -> Result<Vec<u8>, Error> {
        let start = *self
            .frames
            .get(index)
            .ok_or_else(|| Error::Invalid(format!("there is no frame {index}")))?;
        let mut planes = vec![0; self.header.frame_bytes()];
        self.file.seek(SeekFrom::Start(start))?;
        self.file.read_exact(&mut planes)?;
        Ok(planes)
    }
}

/// Where each frame's planes start: after its `FRAME` line, which may carry
/// parameters. A last frame cut short is left out.
fn index(file: &mut BufReader<File>, mut at: u64, frame_bytes: u64) -> Result<Vec<u64>, Error> {
    let length = file.get_ref().metadata()?.len();
    let mut frames = Vec::new();
    let mut line = Vec::new();
    while at < length {
        file.seek(SeekFrom::Start(at))?;
        line.clear();
        file.by_ref()
            .take(MAX_HEADER)
            .read_until(b'\n', &mut line)?;
        let frame_line = line.strip_suffix(b"\n").unwrap_or(&line);
        if frame_line != b"FRAME" && !frame_line.starts_with(b"FRAME ") {
            return Err(Error::Invalid(format!("no FRAME line at byte {at}")));
        }
        let planes = at + line.len() as u64;
        if planes + frame_bytes > length {
            break;
        }
        frames.push(planes);
        at = planes + frame_bytes;
    }
    Ok(frames)
}

/// A file being written.
pub struct Writer {
    file: BufWriter<File>,
    frame_bytes: usize,
}

impl Writer {
    pub fn create(path: &Path, header: &Header, tag_range: bool) -> io::Result<Self> {
        let mut file = BufWriter::new(File::create(path)?);
        file.write_all(header.line(tag_range).as_bytes())?;
        Ok(Self {
            file,
            frame_bytes: header.frame_bytes(),
        })
    }

    pub fn write_frame(&mut self, planes: &[u8]) -> io::Result<()> {
        if planes.len() != self.frame_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "a frame of {} bytes, not the {} its size needs",
                    planes.len(),
                    self.frame_bytes
                ),
            ));
        }
        self.file.write_all(b"FRAME\n")?;
        self.file.write_all(planes)
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.file.flush()?;
        self.file.get_ref().sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> Header {
        Header {
            width: 5,
            height: 3,
            frame_rate: Rational::new(30_000, 1001),
            full_range: false,
        }
    }

    #[test]
    fn odd_sizes_round_the_chroma_planes_up() {
        // 5x3 luma, and two 3x2 chroma planes.
        assert_eq!(header().frame_bytes(), 15 + 2 * 6);
    }

    #[test]
    fn writes_and_reads_back_frames() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("clip.y4m");
        let mut writer = Writer::create(&path, &header(), true).unwrap();
        let frames: Vec<Vec<u8>> = (0..3).map(|n| vec![n * 10; 27]).collect();
        for frame in &frames {
            writer.write_frame(frame).unwrap();
        }
        writer.finish().unwrap();

        let mut reader = Reader::open(&path).unwrap();
        assert_eq!(reader.header, header());
        assert_eq!(reader.frame_count(), 3);
        // Out of order, as a renderer may ask.
        for index in [2, 0, 1] {
            assert_eq!(reader.read_frame(index).unwrap(), frames[index]);
        }
    }

    #[test]
    fn reads_frame_parameters_and_leaves_out_a_cut_frame() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("clip.y4m");
        let mut bytes =
            b"YUV4MPEG2 W2 H2 F25:1 C420jpeg XCOLORRANGE=FULL XYSCSS=420JPEG\n".to_vec();
        bytes.extend(b"FRAME Ixyz\n");
        bytes.extend([1; 6]);
        bytes.extend(b"FRAME\n");
        bytes.extend([2; 4]);
        std::fs::write(&path, bytes).unwrap();

        let mut reader = Reader::open(&path).unwrap();
        assert!(reader.header.full_range);
        assert_eq!(reader.frame_count(), 1);
        assert_eq!(reader.read_frame(0).unwrap(), [1; 6]);
    }

    #[test]
    fn tells_other_files_apart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("clip.y4m");
        std::fs::write(&path, b"\x00\x00\x00\x18ftypmp42").unwrap();
        assert!(matches!(Reader::open(&path), Err(Error::NotY4m)));
        std::fs::write(&path, b"YUV4MPEG2 W2 H2 F25:1 C444\n").unwrap();
        assert!(matches!(Reader::open(&path), Err(Error::Invalid(_))));
    }
}
