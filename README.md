# Celesta media plugin template

A starting point for a [Celesta](https://github.com/celesta-studio/Celesta)
media plugin: a program that reads media files for Celesta (a **decoder**),
or compresses and writes the videos it exports (**video encoders**, **audio
encoders**, and **muxers**).

It comes as a working plugin, `example.y4m`, which reads and writes
uncompressed [YUV4MPEG2](https://wiki.multimedia.cx/index.php/YUV4MPEG2)
(`.y4m`) video in plain Rust, with tests that run it through Celesta's own
plugin discovery and exporter, CI on Linux, macOS, and Windows, and a
workflow that publishes it to the Celesta plugin registry when you push a
version tag.

## Make it yours

1. Create a repository from this template (**Use this template** on GitHub).
2. Rename it. `make test` checks that `plugin.json` and `Cargo.toml` agree
   and that Celesta accepts the plugin, and says what does not match:

   | File | What to change |
   | --- | --- |
   | `plugin.json` | `id`: `<your GitHub login>.<name>`, lowercase (the registry takes only ids under your login). `name`, `description`, `homepage`, and `license`. |
   | `Cargo.toml` | `name`: keep the `celesta-codec-` prefix, such as `celesta-codec-acme-webp`. `description` and `repository`. |
   | `plugin.json` | `executable`: each path ends in the new `name`, such as `bin/linux-x86_64/celesta-codec-acme-webp`. |
   | `LICENSE-MIT` | The copyright holder. Use another license if you like, and say so in `plugin.json`'s `license` (an SPDX expression) and `Cargo.toml`. |

   Then run `make test` once, which updates `Cargo.lock` for the new name,
   and commit it.
3. Write your components: list them under `media` in `plugin.json`, and
   serve them from `src/lib.rs` (see [The code](#the-code)).

## Develop

You need [Rust](https://rustup.rs) and `make` (and `zip` for `make package`).

```sh
make test       # unit tests, and the plugin run through Celesta's discovery and exporter
make lint       # rustfmt and clippy, as CI runs them
make plugin     # the plugin folder: dist/plugins/<id>/
make install    # copy it into your Celesta user plugin folder
```

The export test renders with the GPU. Without one it is skipped with a
message; CI on Linux installs Mesa's software renderer and sets
`CELESTA_REQUIRE_GPU=1`, so there it runs.

### Try it in Celesta

After `make install`, open Celesta, choose **Reload Plugins**, and allow the
plugin when it asks. A `.y4m` file now shows like any video, and the export
page lists **YUV4MPEG2** as a format.

With Celesta's command-line exporter, point it at the plugin folder:

```sh
make plugin
celesta-exporter project.celesta.json out.y4m --plugin-dir dist/plugins
celesta-exporter --list-components --plugin-dir dist/plugins   # what Celesta found
```

The output's extension picks the muxer (`example.y4m/y4m`), and the muxer's
`defaultVideo` codec picks the encoder (`example.y4m/i420`). Name them with
`--muxer` and `--video-encoder`.

## The code

| Path | What it is |
| --- | --- |
| `plugin.json` | The manifest, copied as it is into the plugin folder as `celesta-plugin.json`. |
| `src/main.rs` | The program Celesta starts. It serves the plugin with `celesta_media::protocol::serve` until Celesta closes its standard input. |
| `src/lib.rs` | The plugin: `Y4mCodec`, a `MediaProvider`, with its decoder, video encoder, and muxer. |
| `src/y4m.rs` | The file format, which knows nothing of Celesta. Replace it with your own format's code or a library. |
| `tests/main.rs` | The plugin as Celesta sees it: discovery accepts its folder, the program describes its components, and an export reads and writes `.y4m` through it. |
| `.cargo/config.toml` | Links the program to the C runtime statically on Windows, so it runs without the Visual C++ Redistributable. Celesta does not hand its runtime DLLs to a plugin's program. A native library built against the dynamic C runtime does not link with it: see the file. |

A media plugin lists its components in `plugin.json`'s `media`, and serves
each kind through `MediaProvider`:

| Kind | `plugin.json` | Trait | Does |
| --- | --- | --- | --- |
| Decoder | `decoders` (with the `extensions` it reads) | `Decoder` | `probe`s a file, then decodes the video frame at a time and the whole audio. A file it does not read answers `MediaError::Unsupported` from `probe`, and Celesta asks the next decoder. |
| Video encoder | `videoEncoders` (with the `codecs` it writes and the `inputFormats` it takes) | `VideoEncoder` | Takes rendered frames in one of the pixel formats Celesta offers and gives back packets, with the track's config once it is known. |
| Audio encoder | `audioEncoders` | `AudioEncoder` | The same for the mixed sound. This sample has none: Y4M holds no sound. |
| Muxer | `muxers` (with the `extensions` it writes, the `video` and `audio` codecs it takes, and its defaults) | `Muxer` | Writes the encoders' packets to the output file. |

`describe` tells Celesta whether each component works on this computer
(one that needs a library or hardware can say it is missing) and which
settings it takes. Settings show on the export page and in
`celesta-exporter --describe example.y4m/y4m`; the muxer's `tagRange` is an
example.

Codec names are the part of a [WebCodecs codec string](https://www.w3.org/TR/webcodecs-codec-registry/)
before its first dot (`avc1` for H.264, `mp4a` for AAC), so your encoders
and muxers pair with other plugins' that use the same names.

Celesta's user guide describes media plugins in
[Media plugins](https://celesta.natsuneko.cat/en/docs/media-plugins/) and the
manifest in [Write a plugin](https://celesta.natsuneko.cat/en/docs/plugin-development/#media-plugin-manifests).
The traits' documentation is in the [`celesta-media`](https://docs.rs/celesta-media)
crate.

## Publish

`publish.yml` publishes the plugin to the Celesta plugin registry when you
push a tag `v<version>`:

1. Sign in to the registry with GitHub, claim your publisher name, and
   register the plugin's id to this repository and the workflow file
   `.github/workflows/publish.yml`. The repository must be public: every
   archive carries a GitHub build attestation, which the registry checks.
2. Set the same version in `plugin.json` and `Cargo.toml`, commit, and
   push a matching tag:

   ```sh
   git tag v0.1.0
   git push origin v0.1.0
   ```

The workflow builds the plugin on Linux (x86-64 and arm64), macOS (Apple
silicon), and Windows (x86-64 and arm64), one archive for each key of `plugin.json`'s
`executable` (`make package` writes it to `dist/archives/<id>/<target>.zip`),
and hands them to
[celesta-studio/publish-plugin-action](https://github.com/celesta-studio/publish-plugin-action),
which attests them and sends them to the registry with the workflow's GitHub
OIDC token: there is no secret to set up. A version is published once;
publish a fix as a new version (a re-run of a published version skips it).

Users then install it for every project with
`celesta plugin install --global <id>`.

To build for fewer or more targets, change `executable` in `plugin.json`
and the `matrix` in both workflows together: the publish job checks that
they agree.

## Moving to a new Celesta release

A plugin works with the Celesta versions its `celesta` range names, and
Celesta skips one whose range leaves it out. Before 1.0 a range covers one
minor release (`>=0.11.0, <0.12.0`). For the next one, raise the `celesta-*`
crates in `Cargo.toml` and the range in `plugin.json` together, run
`cargo update` and `make test`, and publish a new version.

## License

MIT OR Apache-2.0, at your option. See [LICENSE-MIT](LICENSE-MIT) and
[LICENSE-APACHE](LICENSE-APACHE).
