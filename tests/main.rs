//! The plugin as Celesta sees it: its folder (`make plugin`'s), found by
//! Celesta's plugin discovery, its program started as Celesta starts it, and
//! an export through Celesta's exporter that reads a `.y4m` with the
//! plugin's decoder and writes one with its encoder and muxer.

use celesta_exporter::{ExportError, ExportOptions, Exporter, media_registry};
use celesta_gpu_renderer::GpuRenderError;
use celesta_media::{
    ComponentKind, Decoder, MediaError, MediaProbe, MediaRegistry, VideoFrame, VideoRequest,
};
use celesta_plugin_host::{InstalledPlugins, PluginEntry, PluginKillSwitch, PluginRole};
use celesta_project::Project;
use plugin::{MANIFEST, Y4mCodec, plugin_id};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The program `cargo test` built from src/main.rs, named after the package,
/// beside the folder of this test binary.
fn program() -> PathBuf {
    let name = format!("{}{}", env!("CARGO_PKG_NAME"), std::env::consts::EXE_SUFFIX);
    let deps = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned();
    deps.parent().unwrap().join(name)
}

fn manifest() -> Value {
    serde_json::from_str(MANIFEST).unwrap()
}

/// This platform as plugin.json's `executable` names it, such as
/// `macos-aarch64`.
fn platform() -> String {
    let (os, arch) = celesta_plugin_host::platform();
    format!("{os}-{arch}")
}

/// The plugin's folder as `make plugin` lays it out, in a temporary folder:
/// plugin.json as `celesta-plugin.json`, and this build's program where
/// plugin.json's `executable` says.
fn plugin_folder() -> (tempfile::TempDir, PathBuf) {
    let parent = tempfile::tempdir().unwrap();
    let folder = parent.path().join(plugin_id());
    let program = manifest()["executable"][platform()]
        .as_str()
        .unwrap_or_else(|| panic!("plugin.json has no executable for {}", platform()))
        .to_owned();
    let program = folder.join(program);
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::copy(self::program(), &program).unwrap();
    std::fs::write(folder.join("celesta-plugin.json"), MANIFEST).unwrap();
    (parent, folder)
}

/// The plugins Celesta discovers in `parent`, failing on anything it
/// skips.
fn discover(parent: &Path) -> Vec<PluginEntry> {
    let (plugins, errors) = celesta_plugin_host::discover(&[parent.to_owned()]);
    assert!(errors.is_empty(), "Celesta skipped something: {errors:#?}");
    plugins
}

/// Celesta's media registry for the plugin folder in `parent`, the plugin
/// started as Celesta starts it.
fn registry(parent: &Path) -> Arc<MediaRegistry> {
    media_registry(&InstalledPlugins {
        plugins: discover(parent),
        ..InstalledPlugins::default()
    })
}

#[test]
fn celesta_accepts_the_plugin_folder() {
    let (parent, folder) = plugin_folder();
    let plugins = discover(parent.path());
    let [plugin] = plugins.as_slice() else {
        panic!("one plugin, not {plugins:#?}");
    };
    assert_eq!(plugin.manifest.id, plugin_id());
    assert!(
        plugin.has_role(PluginRole::Media),
        "plugin.json's roles are [\"media\"]"
    );
    assert_eq!(
        plugin.executable().map(|path| path.canonicalize().unwrap()),
        Some(
            folder
                .join(manifest()["executable"][platform()].as_str().unwrap())
                .canonicalize()
                .unwrap()
        )
    );
}

#[test]
fn the_manifest_agrees_with_cargo_toml() {
    let manifest = manifest();
    assert_eq!(
        manifest["version"],
        env!("CARGO_PKG_VERSION"),
        "plugin.json's version is Cargo.toml's"
    );
    // The program of each target is bin/<target>/<the package's name>.
    let executables = manifest["executable"].as_object().unwrap();
    assert!(!executables.is_empty());
    for (target, path) in executables {
        let suffix = if target.starts_with("windows") {
            ".exe"
        } else {
            ""
        };
        let expected = format!("bin/{target}/{}{suffix}", env!("CARGO_PKG_NAME"));
        assert_eq!(path, &expected, "plugin.json's executable for {target}");
    }
}

#[test]
fn the_program_describes_every_component_as_available() {
    let (parent, _folder) = plugin_folder();
    let registry = registry(parent.path());
    let index = registry.plugin_index(plugin_id()).unwrap();
    let described = registry.describe(index, &PluginKillSwitch::new());
    let ids: Vec<_> = described
        .components
        .iter()
        .map(|component| {
            assert!(component.available, "{component:?}");
            (component.kind, component.id.as_str())
        })
        .collect();
    assert_eq!(
        ids,
        [
            (ComponentKind::Decoder, "y4m"),
            (ComponentKind::VideoEncoder, "i420"),
            (ComponentKind::Muxer, "y4m"),
        ]
    );
}

#[test]
fn the_program_answers_its_flags() {
    let output = std::process::Command::new(program())
        .arg("--manifest")
        .output()
        .unwrap();
    assert!(output.status.success());
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(printed["id"], plugin_id());
    assert_eq!(printed["media"], manifest()["media"]);
    let output = std::process::Command::new(program())
        .arg("--no-such-flag")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

/// Exports hold this: one GPU renderer at a time in a process (some
/// drivers, such as Mesa's lavapipe on Linux CI, crash otherwise), and one
/// media registry, which is global.
fn exclusive() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A `.y4m` of `width` x `height`, at 2 frames a second, with one frame of
/// each (Y, U, V) color.
fn write_y4m(path: &Path, width: usize, height: usize, colors: &[[u8; 3]]) {
    let chroma = width.div_ceil(2) * height.div_ceil(2);
    let mut bytes = format!("YUV4MPEG2 W{width} H{height} F2:1 Ip A1:1 C420mpeg2\n").into_bytes();
    for [y, u, v] in colors {
        bytes.extend(b"FRAME\n");
        bytes.extend(std::iter::repeat_n(*y, width * height));
        bytes.extend(std::iter::repeat_n(*u, chroma));
        bytes.extend(std::iter::repeat_n(*v, chroma));
    }
    std::fs::write(path, bytes).unwrap();
}

/// A `width` x `height`, 2 fps, one-second project that shows the video
/// `source` filling the frame.
fn project(source: &str, width: u32, height: u32) -> Project {
    serde_json::from_value(json!({
        "version": 0,
        "settings": {
            "width": width,
            "height": height,
            "frameRate": { "numerator": 2, "denominator": 1 },
            "sampleRate": 48000,
            "duration": { "value": 1, "timescale": 1 },
        },
        "assets": {
            "clip": { "type": "video", "source": { "type": "file", "path": source } },
        },
        "characters": {},
        "tracks": [{
            "id": "video",
            "name": "Video",
            "kind": "video",
            "items": [{
                "id": "clip",
                "range": {
                    "start": { "value": 0, "timescale": 1 },
                    "duration": { "value": 1, "timescale": 1 },
                },
                "content": { "type": "video", "asset": "clip" },
                // A layer is centered on its position: the frame's center.
                "transform": { "position": { "x": width / 2, "y": height / 2 } },
            }],
        }],
        "properties": {},
    }))
    .unwrap()
}

/// `path`'s probe and its frames at 0 s and 0.5 s, as RGBA, read by the
/// plugin's decoder in this process.
fn read_back(path: &Path) -> (MediaProbe, Vec<VideoFrame>) {
    let mut codec = Y4mCodec::default();
    let probe = codec.probe("y4m", path).unwrap();
    let frames = [0.0, 0.5]
        .map(|time| {
            codec
                .decode_video(
                    "y4m",
                    &VideoRequest {
                        path,
                        time,
                        sequential: None,
                        accepted_pixel_formats: &[],
                    },
                )
                .unwrap()
        })
        .to_vec();
    (probe, frames)
}

fn center(frame: &VideoFrame) -> [u8; 4] {
    let offset = ((frame.height / 2 * frame.width + frame.width / 2) * 4) as usize;
    frame.pixels[offset..offset + 4].try_into().unwrap()
}

fn near(actual: [u8; 4], expected: [u8; 4]) -> bool {
    actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 3)
}

#[test]
fn exports_a_y4m_through_the_plugin_and_reads_it_back() {
    let _exclusive = exclusive();
    let (parent, _folder) = plugin_folder();
    celesta_media::set_registry(Some(registry(parent.path())));

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.y4m");
    // An orange frame, then a blue one.
    write_y4m(&source, 64, 48, &[[150, 60, 190], [60, 200, 110]]);
    let output = directory.path().join("export.y4m");
    // The output's extension picks the muxer, whose default video codec
    // picks the encoder: y4m and i420.
    let exported = Exporter::new(ExportOptions::default()).export_project(
        &project("source.y4m", 64, 48),
        directory.path(),
        &output,
    );
    celesta_media::set_registry(None);
    match exported {
        Ok(()) => {}
        Err(ExportError::Render(GpuRenderError::RequestAdapter(error))) => {
            // CI sets CELESTA_REQUIRE_GPU=1 where it has a (software) GPU.
            assert!(
                std::env::var("CELESTA_REQUIRE_GPU").as_deref() != Ok("1"),
                "the export test needs a GPU adapter: {error}"
            );
            eprintln!("skipping the export test: no GPU adapter: {error}");
            return;
        }
        Err(error) => panic!("export failed: {error}"),
    }

    let (probe, frames) = read_back(&output);
    let video = probe.video.unwrap();
    assert_eq!((video.width, video.height), (64, 48));
    assert_eq!(
        video.frame_rate,
        Some(celesta_composition::Rational::new(2, 1))
    );
    assert_eq!(
        probe
            .duration
            .unwrap()
            .cmp_exact(celesta_composition::Time::new(1, 1)),
        Ok(std::cmp::Ordering::Equal)
    );
    let (_, expected) = read_back(&source);
    for (frame, expected) in frames.iter().zip(&expected) {
        assert!(
            near(center(frame), center(expected)),
            "exported {:?}, source {:?}",
            center(frame),
            center(expected)
        );
    }
}

#[test]
fn another_decoder_gets_a_file_that_is_not_y4m() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("not.y4m");
    std::fs::write(&path, b"\x00\x00\x00\x18ftypmp42").unwrap();
    let error = Y4mCodec::default().probe("y4m", &path).unwrap_err();
    assert!(matches!(error, MediaError::Unsupported { .. }), "{error}");
}
