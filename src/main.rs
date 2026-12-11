//! The plugin's program. Celesta starts it in the plugin's folder, with no
//! arguments, and talks to it over standard input and output
//! (`celesta_media::protocol`) until it closes standard input.

use plugin::{MANIFEST, Y4mCodec, plugin_id};
use std::process::ExitCode;

const USAGE: &str = "\
This is a Celesta media plugin: Celesta starts it as a subprocess.
It is not a command to run by hand.

Options:
  --manifest   Print the manifest Celesta reads from a program installed
               beside it with `cargo install`
  --version    Print the program's name and version
  --help       Print this help";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => serve(),
        ["--manifest"] => {
            // Celesta asks the `celesta-codec-*` programs beside its own
            // for this; the executables are the plugin folder's business.
            let mut manifest: serde_json::Value =
                serde_json::from_str(MANIFEST).expect("plugin.json is JSON");
            manifest
                .as_object_mut()
                .expect("plugin.json is an object")
                .retain(|key, _| {
                    matches!(key.as_str(), "id" | "name" | "version" | "roles" | "media")
                });
            println!("{manifest}");
            ExitCode::SUCCESS
        }
        ["--version" | "-V"] => {
            println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        ["--help" | "-h"] => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn serve() -> ExitCode {
    match celesta_media::protocol::serve(
        &mut Y4mCodec::default(),
        plugin_id(),
        env!("CARGO_PKG_VERSION"),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}: {error}", plugin_id());
            ExitCode::FAILURE
        }
    }
}
