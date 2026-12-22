mod help;
mod page;
mod stream;
mod text;

pub(crate) use help::{GLOBAL_OPTIONS, HelpPage, lay_out_help, show_help, usage_problem};
pub(crate) use page::{Check, Page, Problem, Report, Row, Section, Status};
pub(crate) use stream::{
    ColorWhen, Stream, choose_color, note, print, print_raw, requested_color, width,
};

#[cfg(test)]
mod tests;
