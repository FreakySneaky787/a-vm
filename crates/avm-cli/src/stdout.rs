// SPDX-License-Identifier: Apache-2.0

//! `print!` and `println!` for `avm`. The standard ones panic when the
//! reader of the output is gone, as in `avm test runs | head`; these end
//! `avm` without a message. As textual macros they hide the standard ones
//! in every module declared after this one.

use std::io::{ErrorKind, Write};

/// What a shell reports for a program that a closed pipe ended
/// (128 + SIGPIPE).
const CLOSED_PIPE: i32 = 141;

pub fn write(text: std::fmt::Arguments<'_>) {
    match std::io::stdout().lock().write_fmt(text) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::BrokenPipe => std::process::exit(CLOSED_PIPE),
        Err(e) => panic!("failed printing to stdout: {e}"),
    }
}

macro_rules! print {
    ($($arg:tt)*) => {
        crate::stdout::write(format_args!($($arg)*))
    };
}

macro_rules! println {
    () => {
        crate::stdout::write(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        crate::stdout::write(format_args!("{}\n", format_args!($($arg)*)))
    };
}
