//! Reads the tells that clients pass on from the server.

use std::io::Cursor;

use asheron_rs::gameevents::CommunicationHearDirectSpeech;
use asheron_rs::readers::ACDataType;
use libalembic::link::TELL;

/// The IDs that servers give to players, and not to creatures.
const PLAYERS: std::ops::Range<u32> = 0x5000_0000..0x6000_0000;

/// Which player a message is a tell from. None if it's another message, or from a creature,
/// which can't be answered.
pub fn sender(message: &[u8]) -> Option<String> {
    let tell = message.strip_prefix(&TELL.to_le_bytes())?;
    let tell = CommunicationHearDirectSpeech::read(&mut Cursor::new(tell)).ok()?;
    PLAYERS
        .contains(&tell.sender_id.0)
        .then_some(tell.sender_name)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A tell as servers send it.
    pub fn tell(name: &str, id: u32, text: &str) -> Vec<u8> {
        let mut message = TELL.to_le_bytes().to_vec();
        for text in [text, name] {
            let start = message.len();
            message.extend((text.len() as u16).to_le_bytes());
            message.extend(text.as_bytes());
            message.resize(start + (2 + text.len()).next_multiple_of(4), 0);
        }
        for number in [id, 0x5000_0002, 3, 0] {
            message.extend(number.to_le_bytes());
        }
        message
    }

    #[test]
    fn tells_have_a_sender() {
        for name in ["Bob", "Bo", "Buffy the Buffbot", "+Admin"] {
            let message = tell(name, 0x5000_0001, "Hi, \"you\"");
            assert_eq!(sender(&message).as_deref(), Some(name));
            for end in 0..message.len() {
                assert_eq!(sender(&message[..end]), None);
            }
        }
        assert_eq!(sender(&tell("Town Crier", 0x7000_0001, "Hi")), None);
        let mut other = tell("Bob", 0x5000_0001, "Hi");
        other[0] += 1;
        assert_eq!(sender(&other), None);
    }

    #[test]
    fn servers_cant_claim_more_text_than_there_is() {
        let message = tell("Bob", 0x5000_0001, "Hi, you");
        // The length of the text, and of the name.
        for at in [4, 16] {
            for claim in [
                [0xff; 6],
                [0xff, 0xff, 0xff, 0xff, 0xff, 0x7f],
                [0xfe, 0xff, 0, 0, 0, 0],
            ] {
                let mut message = message.clone();
                message[at..at + 6].copy_from_slice(&claim);
                assert_eq!(sender(&message), None);
            }
        }
    }
}
