use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};

use anstream::{AutoStream, ColorChoice};
use clap::ValueEnum;
use terminal_size::terminal_size_of;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum ColorWhen {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stream {
    Stdout,
    Stderr,
}

pub(crate) fn requested_color(arguments: &[OsString]) -> ColorWhen {
    let mut requested = ColorWhen::Auto;
    let mut words = arguments
        .iter()
        .skip(1)
        .map_while(|argument| argument.to_str().filter(|word| *word != "--"));
    while let Some(word) = words.next() {
        let setting = if word == "--color" {
            words.next()
        } else {
            word.strip_prefix("--color=")
        };
        if let Some(found) = setting.and_then(|text| ColorWhen::from_str(text, false).ok()) {
            requested = found;
        }
    }
    requested
}

pub(crate) fn choose_color(
    requested: ColorWhen,
    variable: impl Fn(&str) -> Option<String>,
) -> ColorChoice {
    let is_set = |name: &str| variable(name).is_some_and(|setting| !setting.is_empty());
    let is_forced = is_set("CLICOLOR_FORCE") && variable("CLICOLOR_FORCE").as_deref() != Some("0");
    match requested {
        ColorWhen::Always => ColorChoice::Always,
        ColorWhen::Never => ColorChoice::Never,
        ColorWhen::Auto if is_set("NO_COLOR") => ColorChoice::Never,
        ColorWhen::Auto if is_forced => ColorChoice::Always,
        ColorWhen::Auto if variable("TERM").as_deref() == Some("dumb") => ColorChoice::Never,
        ColorWhen::Auto => ColorChoice::Auto,
    }
}

pub(super) const fn settled_color(chosen: ColorChoice, is_terminal: bool) -> ColorChoice {
    match chosen {
        ColorChoice::Auto if is_terminal => ColorChoice::Always,
        ColorChoice::Auto => ColorChoice::Never,
        decided => decided,
    }
}

pub(crate) fn width(stream: Stream) -> Option<usize> {
    let (is_terminal, size) = match stream {
        Stream::Stdout => (io::stdout().is_terminal(), terminal_size_of(io::stdout())),
        Stream::Stderr => (io::stderr().is_terminal(), terminal_size_of(io::stderr())),
    };
    let reported = size.map(|(width, _)| usize::from(width.0));
    choose_width(
        is_terminal,
        reported,
        std::env::var("COLUMNS").ok().as_deref(),
    )
}

pub(super) fn choose_width(
    is_terminal: bool,
    reported: Option<usize>,
    variable: Option<&str>,
) -> Option<usize> {
    if !is_terminal {
        return None;
    }
    reported
        .or_else(|| variable?.trim().parse().ok())
        .filter(|width| *width > 0)
}

pub(crate) fn print(text: &str) -> io::Result<()> {
    let color = settled_color(ColorChoice::global(), io::stdout().is_terminal());
    let mut stdout = AutoStream::new(io::stdout().lock(), color);
    settle(
        stdout
            .write_all(text.as_bytes())
            .and_then(|()| stdout.flush()),
    )
}

pub(crate) fn print_raw(bytes: &[u8]) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    settle(stdout.write_all(bytes).and_then(|()| stdout.flush()))
}

pub(crate) fn note(text: &str) {
    let color = settled_color(ColorChoice::global(), io::stderr().is_terminal());
    let mut stderr = AutoStream::new(io::stderr().lock(), color);
    let _ = stderr.write_all(text.as_bytes());
    let _ = stderr.flush();
}

pub(super) fn settle(outcome: io::Result<()>) -> io::Result<()> {
    match outcome {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}
