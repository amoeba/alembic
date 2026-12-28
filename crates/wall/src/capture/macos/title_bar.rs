//! How tall another program's title bars are, to leave them out of its picture.
//!
//! macOS 26 made title bars taller, but only for programs built with its SDK or later. So
//! Wine's can differ from ours, and ScreenCaptureKit only knows the size of whole windows.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use objc2_app_kit::NSRunningApplication;
use objc2_foundation::NSProcessInfo;
use objc2_screen_capture_kit::SCWindow;

const OLD: f64 = 28.0;
const NEW: f64 = 32.0;
/// The first version of macOS with the new ones is 26, which followed 15. But it says it's
/// 16 if we're built with an older SDK.
const NEW_SYSTEM: isize = 16;
/// The last SDK that keeps the old ones. The next was 26, but it's anything above this
/// that counts.
const OLD_SDK: u32 = 15;

/// Enough of a program to have its load commands, which come first.
const HEADER: u64 = 64 * 1024;

/// The height of a window's title bar, or `None` if we can't tell.
pub fn height(window: &SCWindow) -> Option<f64> {
    let system = NSProcessInfo::processInfo().operatingSystemVersion();
    if system.majorVersion < NEW_SYSTEM {
        return Some(OLD);
    }
    let pid = unsafe { window.owningApplication()?.processID() };
    let program = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?
        .executableURL()?
        .path()?
        .to_string();
    height_for(sdk(Path::new(&program))?)
}

fn height_for(sdk: u32) -> Option<f64> {
    // Some linkers leave it out.
    (sdk != 0).then_some(if sdk > OLD_SDK { NEW } else { OLD })
}

/// The major version of the macOS SDK that a program was built with.
fn sdk(program: &Path) -> Option<u32> {
    let mut file = File::open(program).ok()?;
    let mut read = |start: u64| {
        use std::io::{Seek, SeekFrom};
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(start)).ok()?;
        (&mut file).take(HEADER).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    };
    let bytes = read(0)?;
    match first_slice(&bytes) {
        Some(start) => parse_sdk(&read(start.into())?),
        None => parse_sdk(&bytes),
    }
}

/// Where the first program is in a universal one. They're all built with the same SDK.
fn first_slice(bytes: &[u8]) -> Option<u32> {
    const FAT_MAGIC: u32 = 0xcafe_babe;
    let word = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    // After the magic and the count come its CPU type and subtype, then the offset.
    (word(0)? == FAT_MAGIC).then(|| word(16))?
}

/// Find the SDK in a Mach-O header. See <mach-o/loader.h>.
fn parse_sdk(bytes: &[u8]) -> Option<u32> {
    const MH_MAGIC_64: u32 = 0xfeed_facf;
    const LC_VERSION_MIN_MACOSX: u32 = 0x24;
    const LC_BUILD_VERSION: u32 = 0x32;
    let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    if word(0)? != MH_MAGIC_64 {
        return None;
    }
    let count = word(16)?;
    let mut at = 32;
    for _ in 0..count {
        let sdk = match word(at)? {
            LC_VERSION_MIN_MACOSX => Some(word(at + 12)?),
            LC_BUILD_VERSION => Some(word(at + 16)?),
            _ => None,
        };
        if let Some(sdk) = sdk {
            // As in 0xMMMMmmpp.
            return Some(sdk >> 16);
        }
        at += word(at + 4)?.max(8) as usize;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(commands: &[&[u32]]) -> Vec<u8> {
        let mut words = vec![0xfeed_facf, 0, 0, 2, commands.len() as u32, 0, 0, 0];
        words.extend(commands.iter().copied().flatten());
        words.into_iter().flat_map(u32::to_le_bytes).collect()
    }

    #[test]
    fn finds_the_sdk_of_a_program() {
        let other: &[u32] = &[0x19, 16, 0, 0];
        // As Wine's loader has it, and as newer linkers do.
        let old = program(&[other, &[0x24, 16, 0x000a_0700, 0x000d_0000]]);
        assert_eq!(parse_sdk(&old), Some(13));
        let new = program(&[other, &[0x32, 24, 1, 0x000b_0000, 0x001b_0200, 0]]);
        assert_eq!(parse_sdk(&new), Some(27));

        assert_eq!(parse_sdk(&program(&[other])), None);
        assert_eq!(parse_sdk(&old[..50]), None);
        assert_eq!(parse_sdk(b"#!/bin/sh\n"), None);
    }

    #[test]
    fn reads_real_programs() {
        assert!(sdk(&std::env::current_exe().unwrap()).is_some());
        // A universal one.
        assert!(sdk(Path::new("/bin/ls")).is_some());
        assert_eq!(sdk(Path::new("/nowhere")), None);
    }

    #[test]
    fn only_new_programs_have_tall_title_bars() {
        assert_eq!(height_for(13), Some(28.0));
        assert_eq!(height_for(15), Some(28.0));
        assert_eq!(height_for(26), Some(32.0));
        assert_eq!(height_for(0), None);
    }
}
