//! Which build a program is: the UUID that the linker writes into a Mach-O file (#14980).
//!
//! Why: two builds can carry one version number, and a file's change time moves
//! without a new build, so neither tells `setup` whether the running broker is
//! the installed program.
//! What: [`own`] reads the UUID of the running program from memory, so a file
//! that was replaced since the start is not taken for it; [`of_file`] reads the
//! UUID of a program file. The linker derives it from the program's content and
//! signing does not change it. `None` where there is none: another system, a
//! universal file, an unreadable file. `None` never counts as a match.
//! Test: the unit tests below.

use std::fs::File;
use std::io::Read as _;
use std::path::Path;

/// `MH_MAGIC_64`, `MH_EXECUTE` and `LC_UUID` of `<mach-o/loader.h>`.
const MAGIC_64: u32 = 0xfeed_facf;
const EXECUTE: u32 = 2;
const LC_UUID: u32 = 0x1b;
/// The size of `mach_header_64`.
const HEADER: usize = 32;
/// More load commands than any real program has.
const MOST_COMMANDS: usize = 1 << 20;

/// The little-endian word at `at`; both Mac architectures are little-endian.
fn word(bytes: &[u8], at: usize) -> Option<u32> {
    let four = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(four.try_into().ok()?))
}

/// The bytes of load commands that follow a 64-bit program's `header`.
fn commands_len(header: &[u8]) -> Option<usize> {
    if word(header, 0)? != MAGIC_64 || word(header, 12)? != EXECUTE {
        return None;
    }
    let len = usize::try_from(word(header, 20)?).ok()?;
    (len <= MOST_COMMANDS).then_some(len)
}

/// The `LC_UUID` among `commands`, in hex; an empty one names no build.
fn uuid(commands: &[u8]) -> Option<String> {
    let mut rest = commands;
    loop {
        let size = usize::try_from(word(rest, 4)?).ok()?;
        if word(rest, 0)? == LC_UUID {
            let id = rest.get(8..24).filter(|_| size == 24)?;
            return id.iter().any(|b| *b != 0).then(|| hex::encode(id));
        }
        if size < 8 {
            return None;
        }
        rest = rest.get(size..)?;
    }
}

/// The build of the program file at `path`.
///
/// Test: `a_program_file_names_its_build_and_any_other_file_none`.
pub fn of_file(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; HEADER];
    file.read_exact(&mut header).ok()?;
    let mut commands = vec![0u8; commands_len(&header)?];
    file.read_exact(&mut commands).ok()?;
    uuid(&commands)
}

/// The build of the running program.
///
/// Test: `the_running_program_and_its_file_name_one_build`.
#[cfg(target_os = "macos")]
pub fn own() -> Option<String> {
    unsafe extern "C" {
        fn _dyld_get_image_header(index: u32) -> *const u8;
    }
    // SAFETY: the call takes any index and answers null for an unknown one; 0 is the program.
    let image = unsafe { _dyld_get_image_header(0) };
    if image.is_null() {
        return None;
    }
    // SAFETY: a loaded image starts with its header and is never unmapped for the main program.
    let header = unsafe { std::slice::from_raw_parts(image, HEADER) };
    let len = commands_len(header)?;
    // SAFETY: the header says that `len` bytes of load commands follow it in the same mapping.
    uuid(unsafe { std::slice::from_raw_parts(image.add(HEADER), len) })
}

/// No Mach-O, no build.
#[cfg(not(target_os = "macos"))]
pub fn own() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A header that announces `commands`, then the commands.
    fn program(kind: u32, commands: &[u8]) -> Vec<u8> {
        let len = commands.len() as u32;
        let words = [MAGIC_64, 0, 0, kind, 2, len, 0, 0];
        let mut out: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        out.extend_from_slice(commands);
        out
    }

    fn command(kind: u32, body: &[u8]) -> Vec<u8> {
        let mut out = kind.to_le_bytes().to_vec();
        out.extend((body.len() as u32 + 8).to_le_bytes());
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn a_program_file_names_its_build_and_any_other_file_none() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("program");
        let read = |bytes: &[u8]| {
            std::fs::write(&path, bytes).expect("write");
            of_file(&path)
        };
        let commands = [command(0x19, &[0; 64]), command(LC_UUID, &[0xab; 16])].concat();
        let good = program(EXECUTE, &commands);
        assert_eq!(read(&good), Some("ab".repeat(16)));

        let mut endless = program(EXECUTE, &commands);
        endless[HEADER + 4..HEADER + 8].fill(0);
        let mut huge = good.clone();
        huge[20..24].fill(0xff);
        for (name, bytes) in [
            ("a script", b"#!/bin/sh\nexit 0\n".to_vec()),
            ("an empty file", Vec::new()),
            ("a library", program(6, &commands)),
            ("no UUID", program(EXECUTE, &command(0x19, &[0; 64]))),
            (
                "an empty UUID",
                program(EXECUTE, &command(LC_UUID, &[0; 16])),
            ),
            ("a short UUID", program(EXECUTE, &command(LC_UUID, &[1; 8]))),
            ("a cut file", good[..good.len() - 1].to_vec()),
            ("a command of size 0", endless),
            ("a length beyond the file", huge),
        ] {
            assert_eq!(read(&bytes), None, "{name}");
        }
        assert_eq!(of_file(&dir.path().join("absent")), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_running_program_and_its_file_name_one_build() {
        let own = own().expect("the linker writes a UUID");
        assert_eq!(own.len(), 32, "{own}");
        let exe = std::env::current_exe().expect("exe");
        assert_eq!(of_file(&exe), Some(own));
    }
}
