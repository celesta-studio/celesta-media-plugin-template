//! A sample Celesta media plugin: uncompressed YUV4MPEG2 (`.y4m`) video.
//!
//! It has one component of three of the four kinds a media plugin can have,
//! each listed in `plugin.json`'s `media`:
//!
//! - decoder `y4m` reads `.y4m` files, so a project can show them;
//! - video encoder `i420` takes the frames an export renders, as yuv420p
//!   when Celesta's GPU converts them or as RGBA it converts itself, and
//!   gives each back as one packet of codec `i420`;
//! - muxer `y4m` writes those packets to a `.y4m` file, so
//!   `celesta-exporter project.celesta.json out.y4m` exports one.
//!
//! The fourth kind, an audio encoder, would be `audio_encoder` below (Y4M
//! holds no sound). [`Y4mCodec`] is the [`MediaProvider`] the program
//! (`src/main.rs`) serves; tests can also run it in their own process
//! through [`registered`]. `src/y4m.rs` is the file format itself.

mod y4m;

use celesta_composition::{Rational, Time};
use celesta_media::settings::validate;
use celesta_media::{
    AudioBuffer, ComponentDescription, ComponentKind, DecodedChromaLocation, DecodedColor,
    DecodedMatrix, DecodedPixelFormat, DecodedRange, Decoder, Encoded, InvalidSetting, MediaError,
    MediaProbe, MediaProvider, MediaRegistry, Muxer, MuxerRequest, Packet, PixelFormat,
    ProviderFactory, RegisteredPlugin, SessionId, SettingField, SettingKind, SettingValue,
    Settings, Track, TrackConfig, TrackPacket, VideoColor, VideoEncoder, VideoEncoderOpened,
    VideoEncoderRequest, VideoFrame, VideoRequest, VideoStream, timestamps_match,
};
use celesta_plugin_host::{MediaManifest, MediaOrigin};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::SystemTime;

/// `plugin.json`: the manifest Celesta reads from the plugin's folder, built
/// into the program so it knows its own id.
pub const MANIFEST: &str = include_str!("../plugin.json");

static PLUGIN: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(MANIFEST).expect("plugin.json is JSON"));

/// The plugin's id, as `plugin.json` gives it.
pub fn plugin_id() -> &'static str {
    PLUGIN["id"].as_str().expect("plugin.json has an id")
}

/// The components' ids, as `plugin.json` lists them under `media`.
pub const DECODER_ID: &str = "y4m";
pub const VIDEO_ENCODER_ID: &str = "i420";
pub const MUXER_ID: &str = "y4m";

/// The codec the encoder writes and the muxer takes: uncompressed yuv420p.
pub const CODEC: &str = "i420";

/// The muxer's setting that writes the `XCOLORRANGE` tag.
const TAG_RANGE: &str = "tagRange";

/// How many files the decoder keeps open.
const OPEN_FILES: usize = 8;

/// `plugin.json`'s `media`, as Celesta reads it.
pub fn media_manifest() -> MediaManifest {
    let (media, problems) = MediaManifest::from_json(PLUGIN["media"].clone());
    assert!(problems.is_empty(), "plugin.json's media: {problems:?}");
    media
}

/// The plugin as Celesta registers it, running [`Y4mCodec`] in this
/// process: for tests and tools that need no plugin folder.
pub fn registered() -> RegisteredPlugin {
    RegisteredPlugin {
        id: plugin_id().to_owned(),
        name: PLUGIN["name"].as_str().unwrap_or(plugin_id()).to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        origin: MediaOrigin::User,
        directory: PathBuf::new(),
        executable: None,
        media: media_manifest(),
        factory: Y4mCodec::factory(),
    }
}

/// Makes [`registered`] the only media plugin every media backend made from
/// now on uses.
pub fn install() {
    celesta_media::set_registry(Some(Arc::new(MediaRegistry::new(vec![registered()]))));
}

/// What `describe` says of each component: all three always work, as they
/// need nothing from the computer. A component that needs a library or a
/// GPU says here whether it has one ([`ComponentDescription::unavailable`]).
fn describe() -> Vec<ComponentDescription> {
    let component = |kind, id: &str| ComponentDescription {
        kind,
        id: id.to_owned(),
        available: true,
        reason: None,
        settings: Vec::new(),
        input_formats: Vec::new(),
        transports: Vec::new(),
        sample_rates: None,
        channels: Vec::new(),
    };
    vec![
        component(ComponentKind::Decoder, DECODER_ID),
        ComponentDescription {
            // The formats it takes, best first. Celesta offers yuv420p
            // only when a hardware GPU converts the frames, and RGBA always,
            // so an encoder takes `rgba8` (or `rgba16`) too.
            input_formats: vec![PixelFormat::Yuv420p, PixelFormat::Rgba8],
            // Frames may come through memory shared with Celesta, which
            // `celesta_media::protocol::serve` reads for us, or the pipe.
            transports: vec!["sharedMemory".to_owned(), "pipe".to_owned()],
            ..component(ComponentKind::VideoEncoder, VIDEO_ENCODER_ID)
        },
        ComponentDescription {
            settings: muxer_settings(),
            ..component(ComponentKind::Muxer, MUXER_ID)
        },
    ]
}

/// The muxer's settings, which the export page shows and
/// `celesta-exporter --describe example.y4m/y4m` lists.
fn muxer_settings() -> Vec<SettingField> {
    vec![SettingField {
        key: TAG_RANGE.to_owned(),
        label: "Tag the color range".to_owned(),
        default: SettingValue::Boolean(true),
        kind: SettingKind::Boolean,
        description: Some(
            "Writes XCOLORRANGE, which tells FFmpeg the samples are limited range.".to_owned(),
        ),
        group: None,
        advanced: false,
        visible_when: Default::default(),
    }]
}

/// `given` checked against `schema`, with the defaults filled in.
fn settings_for(schema: &[SettingField], given: &Settings) -> Result<Settings, MediaError> {
    validate(schema, given)
        .map_err(|InvalidSetting { key, message }| MediaError::InvalidSettings { key, message })
}

fn check(kind: &str, component: &str, id: &str) -> Result<(), MediaError> {
    if component == id {
        Ok(())
    } else {
        Err(MediaError::Codec(format!(
            "{} has no {kind} {component:?}",
            plugin_id()
        )))
    }
}

fn no_session(session: SessionId) -> MediaError {
    MediaError::Codec(format!("no open session {}", session.0))
}

fn io_error(path: &Path, error: std::io::Error) -> MediaError {
    if error.kind() == std::io::ErrorKind::NotFound {
        MediaError::NotFound(path.to_owned())
    } else {
        MediaError::Codec(format!("{}: {error}", path.display()))
    }
}

/// The index of the first frame at or after `time` seconds, the frame other
/// decoders serve too: a time a rounding error past a frame still lands on
/// that frame.
fn first_frame_at_or_after(time: f64, frame_rate: Rational) -> usize {
    let fps = f64::from(frame_rate.numerator) / f64::from(frame_rate.denominator);
    let after = (time * fps).ceil() as usize;
    match after.checked_sub(1) {
        Some(before) if timestamps_match(before as f64 / fps, time) => before,
        _ => after,
    }
}

/// A file the decoder has open, and the file's state when it was opened.
struct Source {
    reader: y4m::Reader,
    modified: Option<SystemTime>,
    length: u64,
}

/// An open video encoder.
struct EncoderSession {
    width: u32,
    height: u32,
    /// The format Celesta sends frames in: yuv420p, or RGBA to convert.
    input: PixelFormat,
    frame_bytes: usize,
    frame_duration: i64,
    /// Whether the track's config has not been answered yet: it goes with
    /// the first packets.
    config_due: bool,
}

/// An open muxer.
struct MuxerSession {
    output: PathBuf,
    writer: y4m::Writer,
}

/// The plugin: what its program serves.
#[derive(Default)]
pub struct Y4mCodec {
    sources: HashMap<PathBuf, Source>,
    encoders: HashMap<SessionId, EncoderSession>,
    muxers: HashMap<SessionId, MuxerSession>,
    /// The last session number given: encoders and muxers count together.
    last_session: u64,
}

impl Y4mCodec {
    /// Makes a [`Y4mCodec`] in this process, as [`registered`] does.
    pub fn factory() -> ProviderFactory {
        Arc::new(|_, _| Ok(Box::new(Self::default()) as Box<dyn MediaProvider>))
    }

    fn next_session(&mut self) -> SessionId {
        self.last_session += 1;
        SessionId(self.last_session)
    }

    /// The open file at `path`, opened again when it changed since. A file
    /// that is not a YUV4MPEG2 file is [`MediaError::Unsupported`], which
    /// tells Celesta to ask the next decoder.
    fn source(&mut self, path: &Path) -> Result<&mut Source, MediaError> {
        let metadata = std::fs::metadata(path).map_err(|error| io_error(path, error))?;
        let (modified, length) = (metadata.modified().ok(), metadata.len());
        let fresh = self
            .sources
            .get(path)
            .is_some_and(|source| source.modified == modified && source.length == length);
        if !fresh {
            let reader = y4m::Reader::open(path).map_err(|error| match error {
                y4m::Error::NotY4m => MediaError::Unsupported {
                    path: path.to_owned(),
                    tried: Vec::new(),
                },
                y4m::Error::Invalid(message) => {
                    MediaError::Codec(format!("{}: {message}", path.display()))
                }
                y4m::Error::Io(error) => io_error(path, error),
            })?;
            if self.sources.len() >= OPEN_FILES {
                self.sources.clear();
            }
            self.sources.insert(
                path.to_owned(),
                Source {
                    reader,
                    modified,
                    length,
                },
            );
        }
        Ok(self.sources.get_mut(path).expect("opened above"))
    }

    /// [`Self::source`] for a decode: only a probe answers that a file is
    /// not one the decoder reads.
    fn source_to_decode(&mut self, path: &Path) -> Result<&mut Source, MediaError> {
        self.source(path).map_err(|error| match error {
            MediaError::Unsupported { path, .. } => {
                MediaError::Codec(format!("{} is not a YUV4MPEG2 file", path.display()))
            }
            error => error,
        })
    }
}

impl MediaProvider for Y4mCodec {
    fn describe(&mut self) -> Result<Vec<ComponentDescription>, MediaError> {
        Ok(describe())
    }

    fn decoder(&mut self) -> Option<&mut dyn Decoder> {
        Some(self)
    }

    fn video_encoder(&mut self) -> Option<&mut dyn VideoEncoder> {
        Some(self)
    }

    fn muxer(&mut self) -> Option<&mut dyn Muxer> {
        Some(self)
    }
}

impl Decoder for Y4mCodec {
    fn probe(&mut self, decoder: &str, path: &Path) -> Result<MediaProbe, MediaError> {
        check("decoder", decoder, DECODER_ID)?;
        let source = self.source(path)?;
        let header = source.reader.header;
        let duration = Time::frames(source.reader.frame_count() as i64, header.frame_rate).ok();
        Ok(MediaProbe {
            duration,
            video: Some(VideoStream {
                index: 0,
                codec: Some(CODEC.to_owned()),
                width: header.width,
                height: header.height,
                frame_rate: Some(header.frame_rate),
                duration,
                // Y4M tags none of them.
                color: VideoColor::default(),
            }),
            audio: Vec::new(),
        })
    }

    fn decode_video(
        &mut self,
        decoder: &str,
        request: &VideoRequest<'_>,
    ) -> Result<VideoFrame, MediaError> {
        check("decoder", decoder, DECODER_ID)?;
        if !request.time.is_finite() || request.time < 0.0 {
            return Err(MediaError::InvalidTimestamp(request.time));
        }
        let source = self.source_to_decode(request.path)?;
        let header = source.reader.header;
        let count = source.reader.frame_count();
        if count == 0 {
            return Err(MediaError::NoVideoStream(request.path.to_owned()));
        }
        // Past the end, the last frame stays.
        let index = first_frame_at_or_after(request.time, header.frame_rate).min(count - 1);
        let planes = source
            .reader
            .read_frame(index)
            .map_err(|error| MediaError::Codec(format!("{}: {error:?}", request.path.display())))?;
        // Y4M does not say its matrix: BT.709, which Celesta exports with.
        let color = DecodedColor {
            matrix: DecodedMatrix::Bt709,
            range: if header.full_range {
                DecodedRange::Full
            } else {
                DecodedRange::Limited
            },
            chroma_location: DecodedChromaLocation::Left,
        };
        let frame = VideoFrame::new(
            header.width,
            header.height,
            DecodedPixelFormat::Yuv420p,
            Some(color),
            planes,
        )?;
        // Celesta converts YUV on the GPU when it can take it; otherwise the
        // frame goes as RGBA.
        if request.accepts(DecodedPixelFormat::Yuv420p) {
            Ok(frame)
        } else {
            frame.to_rgba()
        }
    }

    fn decode_audio(
        &mut self,
        decoder: &str,
        path: &Path,
        sample_rate: u32,
        channels: u16,
    ) -> Result<AudioBuffer, MediaError> {
        check("decoder", decoder, DECODER_ID)?;
        self.source_to_decode(path)?;
        // Y4M holds no sound: no samples.
        Ok(AudioBuffer {
            sample_rate,
            channels,
            samples: Vec::new(),
        })
    }
}

impl VideoEncoder for Y4mCodec {
    fn open_video(
        &mut self,
        request: &VideoEncoderRequest<'_>,
    ) -> Result<VideoEncoderOpened, MediaError> {
        check("video encoder", request.component, VIDEO_ENCODER_ID)?;
        // No settings: any given is refused, naming it.
        settings_for(&[], request.settings)?;
        // yuv420p is what the file holds; RGBA, which Celesta always
        // offers, is converted here.
        let input = [PixelFormat::Yuv420p, PixelFormat::Rgba8]
            .into_iter()
            .find(|format| request.offered.contains(format))
            .ok_or_else(|| {
                MediaError::Codec(format!(
                    "{VIDEO_ENCODER_ID} takes yuv420p or rgba8, and neither was offered ({:?})",
                    request.offered
                ))
            })?;
        let session = self.next_session();
        self.encoders.insert(
            session,
            EncoderSession {
                width: request.width,
                height: request.height,
                input,
                frame_bytes: input.frame_bytes(request.width, request.height),
                // The timescale is the frame rate's numerator, so a frame
                // lasts its denominator.
                frame_duration: i64::from(request.frame_rate.denominator),
                config_due: true,
            },
        );
        Ok(VideoEncoderOpened {
            session,
            input,
            alpha: false,
        })
    }

    fn encode_video(
        &mut self,
        session: SessionId,
        pts: i64,
        frame: Vec<u8>,
    ) -> Result<Encoded, MediaError> {
        let encoder = self
            .encoders
            .get_mut(&session)
            .ok_or_else(|| no_session(session))?;
        if frame.len() != encoder.frame_bytes {
            return Err(MediaError::Codec(format!(
                "a frame of {} bytes, not {}",
                frame.len(),
                encoder.frame_bytes
            )));
        }
        let frame = match encoder.input {
            PixelFormat::Rgba8 => rgba_to_i420(&frame, encoder.width, encoder.height),
            _ => frame,
        };
        // Uncompressed: the frame is the packet. A real encoder may hold
        // frames back and answer none until it has enough.
        Ok(Encoded {
            packets: vec![Packet {
                pts,
                dts: pts,
                duration: encoder.frame_duration,
                key: true,
                bytes: frame,
                additional: Vec::new(),
            }],
            config: std::mem::take(&mut encoder.config_due).then(config),
        })
    }

    fn finish_video(&mut self, session: SessionId) -> Result<Encoded, MediaError> {
        let encoder = self
            .encoders
            .remove(&session)
            .ok_or_else(|| no_session(session))?;
        // Nothing held back; the config, if no frame came.
        Ok(Encoded {
            packets: Vec::new(),
            config: encoder.config_due.then(config),
        })
    }

    fn abort_video(&mut self, session: SessionId) {
        self.encoders.remove(&session);
    }
}

/// Opaque RGBA8 (the encoder keeps no alpha) as BT.709 limited-range I420,
/// what [`PixelFormat::Yuv420p`] holds: each chroma sample from the average
/// of the up to 2x2 pixels it covers.
fn rgba_to_i420(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    const KR: f32 = 0.2126;
    const KB: f32 = 0.0722;
    const KG: f32 = 1.0 - KR - KB;
    let (width, height) = (width as usize, height as usize);
    let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
    let sample = |value: f32| value.round().clamp(0.0, 255.0) as u8;
    let pixel = |x: usize, y: usize| {
        let at = (y * width + x) * 4;
        [rgba[at], rgba[at + 1], rgba[at + 2]].map(f32::from)
    };
    let luma = |[r, g, b]: [f32; 3]| KR * r + KG * g + KB * b;

    let mut out = Vec::with_capacity(width * height + 2 * chroma_width * chroma_height);
    for y in 0..height {
        for x in 0..width {
            out.push(sample(16.0 + 219.0 / 255.0 * luma(pixel(x, y))));
        }
    }
    let mut v = Vec::with_capacity(chroma_width * chroma_height);
    for cy in 0..chroma_height {
        for cx in 0..chroma_width {
            let (mut sum, mut count) = ([0.0; 3], 0.0);
            for y in 2 * cy..(2 * cy + 2).min(height) {
                for x in 2 * cx..(2 * cx + 2).min(width) {
                    let rgb = pixel(x, y);
                    for channel in 0..3 {
                        sum[channel] += rgb[channel];
                    }
                    count += 1.0;
                }
            }
            let [r, g, b] = sum.map(|channel| channel / count);
            let y = luma([r, g, b]);
            out.push(sample(128.0 + 224.0 / 255.0 * (b - y) / (2.0 * (1.0 - KB))));
            v.push(sample(128.0 + 224.0 / 255.0 * (r - y) / (2.0 * (1.0 - KR))));
        }
    }
    out.extend(v);
    out
}

/// The track config the encoder answers: the codec, and no decoder
/// configuration (an H.264 encoder would give its avcC here).
fn config() -> TrackConfig {
    TrackConfig {
        codec: CODEC.to_owned(),
        description: None,
    }
}

impl Muxer for Y4mCodec {
    fn open_muxer(&mut self, request: &MuxerRequest<'_>) -> Result<SessionId, MediaError> {
        check("muxer", request.component, MUXER_ID)?;
        let settings = settings_for(&muxer_settings(), request.settings)?;
        let tag_range = settings.get(TAG_RANGE) != Some(&SettingValue::Boolean(false));
        let [
            Track::Video {
                config,
                width,
                height,
                frame_rate,
                color,
                ..
            },
        ] = request.tracks
        else {
            return Err(MediaError::Codec(
                "a YUV4MPEG2 file holds one video track and no sound".to_owned(),
            ));
        };
        if config.codec.split('.').next() != Some(CODEC) {
            return Err(MediaError::Codec(format!(
                "a YUV4MPEG2 file holds {CODEC} video, not {}",
                config.codec
            )));
        }
        let header = y4m::Header {
            width: *width,
            height: *height,
            frame_rate: *frame_rate,
            full_range: color.range == "full",
        };
        let writer = y4m::Writer::create(request.output, &header, tag_range)
            .map_err(|error| io_error(request.output, error))?;
        let session = self.next_session();
        self.muxers.insert(
            session,
            MuxerSession {
                output: request.output.to_owned(),
                writer,
            },
        );
        Ok(session)
    }

    fn write_packets(
        &mut self,
        session: SessionId,
        packets: &[TrackPacket],
    ) -> Result<(), MediaError> {
        let muxer = self
            .muxers
            .get_mut(&session)
            .ok_or_else(|| no_session(session))?;
        // Celesta sends a constant frame rate's packets in order, so each
        // packet is the next frame.
        for TrackPacket { packet, .. } in packets {
            muxer
                .writer
                .write_frame(&packet.bytes)
                .map_err(|error| io_error(&muxer.output, error))?;
        }
        Ok(())
    }

    fn finish_muxer(&mut self, session: SessionId) -> Result<Vec<PathBuf>, MediaError> {
        let muxer = self
            .muxers
            .remove(&session)
            .ok_or_else(|| no_session(session))?;
        muxer
            .writer
            .finish()
            .map_err(|error| io_error(&muxer.output, error))?;
        Ok(vec![muxer.output])
    }

    fn abort_muxer(&mut self, session: SessionId) -> Vec<PathBuf> {
        // The file written so far, for Celesta to remove.
        self.muxers
            .remove(&session)
            .map(|muxer| vec![muxer.output])
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_a_rounding_error_early_or_late_is_that_frame() {
        let rate = Rational::new(30_000, 1001);
        let second = 1001.0 / 30_000.0;
        assert_eq!(first_frame_at_or_after(0.0, rate), 0);
        assert_eq!(first_frame_at_or_after(2.0 * second + 1e-12, rate), 2);
        assert_eq!(first_frame_at_or_after(2.0 * second - 1e-12, rate), 2);
        // Between two frames, the later one.
        assert_eq!(first_frame_at_or_after(2.5 * second, rate), 3);
    }

    #[test]
    fn converts_rgba_to_limited_range_i420() {
        // 3x1: white, black, red; chroma covers 2x1 and 1x1.
        let rgba = [255, 255, 255, 255, 0, 0, 0, 255, 255, 0, 0, 255];
        let i420 = rgba_to_i420(&rgba, 3, 1);
        assert_eq!(i420.len(), PixelFormat::Yuv420p.frame_bytes(3, 1));
        // Y: white 235, black 16, red 16 + 219 * 0.2126.
        assert_eq!(&i420[..3], &[235, 16, 63]);
        // U then V: grey (the white and black average) has none; red is
        // BT.709's (102, 240).
        assert_eq!(&i420[3..], &[128, 102, 128, 240]);
    }

    #[test]
    fn describes_what_plugin_json_lists() {
        let media = media_manifest();
        let described: Vec<_> = describe().into_iter().map(|c| (c.kind, c.id)).collect();
        let mut listed: Vec<_> = Vec::new();
        listed.extend(
            media
                .decoders
                .iter()
                .map(|c| (ComponentKind::Decoder, c.id.clone())),
        );
        listed.extend(
            media
                .video_encoders
                .iter()
                .map(|c| (ComponentKind::VideoEncoder, c.id.clone())),
        );
        listed.extend(
            media
                .audio_encoders
                .iter()
                .map(|c| (ComponentKind::AudioEncoder, c.id.clone())),
        );
        listed.extend(
            media
                .muxers
                .iter()
                .map(|c| (ComponentKind::Muxer, c.id.clone())),
        );
        assert_eq!(described, listed);
    }
}
