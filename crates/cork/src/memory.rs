//! Reads what a client is doing from its memory, without changing anything.
//!
//! The addresses are for the final (2016) acclient.exe. The layouts are from the
//! symbols of the 2013 build, and are the same.

use libalembic::characters::{Character, ClientState, Screen};
use libalembic::injector::is_known_client;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_VM_READ};

/// `UIFlow::m_instance`
const UI_FLOW: u32 = 0x0083_e72c;
/// `UIFlow::_curMode`
const UI_MODE: u32 = 0x8c;
const MODE_LOGIN: u32 = 0x1000_000a;
const MODE_WORLD: u32 = 0x1000_0008;
/// `UIFlow::_data`, a `UIPersistantData`
const UI_DATA: u32 = 0x98;

// In `UIPersistantData`. Its `CharacterSet` starts at 4.
const CHARACTERS: u32 = 0x10;
const CHARACTER_COUNT: u32 = 0x18;
const SLOTS: u32 = 0x2c;
const RECEIVED: u32 = 0x48;
const SELECTED: u32 = 0x4c;

/// Size of a `CharacterIdentity`: vtable, ID, name, seconds greyed out.
const CHARACTER_SIZE: u32 = 0x10;
/// Where the text starts in the buffer that a string points to.
const TEXT: u32 = 0x14;

/// More than any server allows, in case we read something that isn't a count.
const MAX_CHARACTERS: u32 = 100;

struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl Process {
    fn bytes<const N: usize>(&self, address: u32) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        unsafe {
            ReadProcessMemory(
                self.0,
                address as usize as *const _,
                bytes.as_mut_ptr().cast(),
                N,
                None,
            )
        }
        .ok()?;
        Some(bytes)
    }

    fn u32(&self, address: u32) -> Option<u32> {
        self.bytes(address).map(u32::from_le_bytes)
    }

    fn pointer(&self, address: u32) -> Option<u32> {
        self.u32(address).filter(|pointer| *pointer != 0)
    }

    fn text(&self, address: u32) -> Option<String> {
        let mut text = Vec::new();
        // A byte at a time, as reading past the end of its memory would fail.
        while text.len() < 64 {
            match self.bytes::<1>(address + text.len() as u32)? {
                [0] => break,
                // The client uses Windows-1252, which matches Latin-1 for letters.
                [byte] => text.push(char::from(byte)),
            }
        }
        Some(text.into_iter().collect())
    }
}

/// None if the client isn't ready, or isn't a build we know.
pub fn client_state(pid: u32) -> Option<ClientState> {
    let process = Process(unsafe { OpenProcess(PROCESS_VM_READ, false, pid) }.ok()?);
    if !is_known_client(process.0) {
        return None;
    }
    let flow = process.pointer(UI_FLOW)?;
    let data = process.pointer(flow + UI_DATA)?;
    if process.bytes::<1>(data + RECEIVED)? == [0] {
        return Some(ClientState::default());
    }

    let first = process.u32(data + CHARACTERS)?;
    let count = process.u32(data + CHARACTER_COUNT)?;
    if count > MAX_CHARACTERS {
        return None;
    }
    let characters = (0..count)
        .map(|i| {
            let character = first + i * CHARACTER_SIZE;
            Some(Character {
                id: process.u32(character + 4)?,
                name: process.text(process.pointer(character + 8)? + TEXT)?,
                deleting: process.u32(character + 12)? != 0,
            })
        })
        .collect::<Option<_>>()?;

    Some(ClientState {
        screen: match process.u32(flow + UI_MODE)? {
            MODE_LOGIN => Screen::Login,
            MODE_WORLD => Screen::World,
            _ => Screen::Other,
        },
        characters,
        slots: process.u32(data + SLOTS)?,
        selected: process.pointer(data + SELECTED),
    })
}
