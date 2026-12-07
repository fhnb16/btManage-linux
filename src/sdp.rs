//! Finding the RFCOMM channel of a service in a device's SDP record, the way
//! a phone does before it opens a maker's serial port: a Service Search
//! Attribute request over L2CAP (PSM 1) for the service's UUID, asking for the
//! protocol descriptor list, which names the channel. BlueZ is not involved.
//!
//! Building the request and reading the answer are plain functions, tested
//! everywhere; the asking runs on Linux only. Not run against a device yet.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::time::Duration;

use crate::btsocket::Socket;

/// The PSM of the SDP server.
const PSM: u16 = 1;
const SEARCH_ATTRIBUTE_REQUEST: u8 = 0x06;
const SEARCH_ATTRIBUTE_RESPONSE: u8 = 0x07;
/// The attribute that lists the protocols of a service.
const PROTOCOL_DESCRIPTOR_LIST: u16 = 0x0004;
/// RFCOMM's UUID on the Bluetooth base.
const RFCOMM: u16 = 0x0003;
/// How long the device has to answer.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Continuations followed at most: a record of one attribute fits in one or two.
const MAX_PARTS: usize = 16;

/// The 16 bytes of a UUID written `0000110b-0000-1000-8000-00805f9b34fb`.
pub fn uuid_bytes(text: &str) -> Option<[u8; 16]> {
    let digits: Vec<u8> = text.bytes().filter(|byte| *byte != b'-').collect();
    if digits.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (index, byte) in out.iter_mut().enumerate() {
        let pair = std::str::from_utf8(&digits[index * 2..index * 2 + 2]).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

/// A Service Search Attribute request for one service, asking for its
/// protocol descriptor list.
pub fn request(transaction: u16, uuid: &[u8; 16], continuation: &[u8]) -> Vec<u8> {
    let mut parameters = Vec::with_capacity(40);
    // The search pattern: a sequence of one 128-bit UUID.
    parameters.extend_from_slice(&[0x35, 17, 0x1C]);
    parameters.extend_from_slice(uuid);
    // The most attribute bytes to send back at once.
    parameters.extend_from_slice(&0x0400u16.to_be_bytes());
    // The attributes: a sequence of one 16-bit identifier.
    parameters.extend_from_slice(&[0x35, 3, 0x09]);
    parameters.extend_from_slice(&PROTOCOL_DESCRIPTOR_LIST.to_be_bytes());
    // The continuation state, empty the first time.
    parameters.push(u8::try_from(continuation.len()).unwrap_or(0));
    parameters.extend_from_slice(continuation);

    let mut pdu = vec![SEARCH_ATTRIBUTE_REQUEST];
    pdu.extend_from_slice(&transaction.to_be_bytes());
    pdu.extend_from_slice(&u16::try_from(parameters.len()).unwrap_or(0).to_be_bytes());
    pdu.extend_from_slice(&parameters);
    pdu
}

/// One part of the answer: its bytes of the attribute lists, and the
/// continuation state to send for the next part (empty after the last).
pub fn response(pdu: &[u8], transaction: u16) -> Option<(Vec<u8>, Vec<u8>)> {
    if pdu.len() < 7 || pdu[0] != SEARCH_ATTRIBUTE_RESPONSE {
        return None;
    }
    if u16::from_be_bytes([pdu[1], pdu[2]]) != transaction {
        return None;
    }
    let count = usize::from(u16::from_be_bytes([pdu[5], pdu[6]]));
    let lists = pdu.get(7..7 + count)?;
    let state_length = usize::from(*pdu.get(7 + count)?);
    let state = pdu.get(8 + count..8 + count + state_length)?;
    Some((lists.to_vec(), state.to_vec()))
}

/// A data element of SDP, as far as finding a channel needs.
#[derive(Debug, PartialEq)]
enum Element {
    Uint(u64),
    Uuid(Vec<u8>),
    Sequence(Vec<Element>),
    Other,
}

/// Reads the data elements in `bytes`, one after another.
fn elements(mut bytes: &[u8]) -> Option<Vec<Element>> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let (element, rest) = element(bytes)?;
        out.push(element);
        bytes = rest;
    }
    Some(out)
}

fn element(bytes: &[u8]) -> Option<(Element, &[u8])> {
    let header = *bytes.first()?;
    let kind = header >> 3;
    let (length, start) = match header & 7 {
        0 if kind == 0 => (0, 1),
        0 => (1, 1),
        1 => (2, 1),
        2 => (4, 1),
        3 => (8, 1),
        4 => (16, 1),
        5 => (usize::from(*bytes.get(1)?), 2),
        6 => (
            usize::from(u16::from_be_bytes([*bytes.get(1)?, *bytes.get(2)?])),
            3,
        ),
        _ => {
            let size = bytes.get(1..5)?;
            (
                usize::try_from(u32::from_be_bytes([size[0], size[1], size[2], size[3]])).ok()?,
                5,
            )
        }
    };
    let body = bytes.get(start..start + length)?;
    let rest = &bytes[start + length..];
    let element = match kind {
        1 if length <= 8 => Element::Uint(
            body.iter()
                .fold(0, |sum, byte| (sum << 8) | u64::from(*byte)),
        ),
        3 => Element::Uuid(body.to_vec()),
        6 | 7 => Element::Sequence(elements(body)?),
        _ => Element::Other,
    };
    Some((element, rest))
}

/// Whether a UUID element is the 16-bit one given, written short or on the
/// Bluetooth base.
fn is_short(uuid: &[u8], short: u16) -> bool {
    const BASE: [u8; 12] = [
        0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB,
    ];
    let [high, low] = short.to_be_bytes();
    match uuid.len() {
        2 => uuid == [high, low],
        4 => uuid == [0, 0, high, low],
        16 => uuid[..4] == [0, 0, high, low] && uuid[4..] == BASE,
        _ => false,
    }
}

/// The RFCOMM channel named anywhere in the attribute lists of an answer: the
/// protocol descriptor that is RFCOMM's UUID followed by a number.
pub fn rfcomm_channel(lists: &[u8]) -> Option<u8> {
    fn find(elements: &[Element]) -> Option<u8> {
        if let [Element::Uuid(uuid), Element::Uint(channel), ..] = elements
            && is_short(uuid, RFCOMM)
        {
            return u8::try_from(*channel)
                .ok()
                .filter(|channel| (1..=30).contains(channel));
        }
        elements.iter().find_map(|element| match element {
            Element::Sequence(inner) => find(inner),
            _ => None,
        })
    }
    find(&elements(lists)?)
}

/// Asks a device which RFCOMM channel the service `uuid` is on. None when the
/// device has no such service or did not answer.
pub fn find_channel(address: u64, uuid: &str) -> Option<u8> {
    let uuid = uuid_bytes(uuid)?;
    let socket = Socket::l2cap(address, PSM).ok()?;
    socket.set_timeout(TIMEOUT);
    let mut lists = Vec::new();
    let mut continuation = Vec::new();
    let mut buffer = [0u8; 1024];
    for part in 0..MAX_PARTS {
        let transaction = u16::try_from(part + 1).unwrap_or(1);
        socket
            .send(&request(transaction, &uuid, &continuation))
            .ok()?;
        let length = socket.recv(&mut buffer).ok()?;
        let (bytes, next) = response(&buffer[..length], transaction)?;
        lists.extend_from_slice(&bytes);
        if next.is_empty() {
            break;
        }
        continuation = next;
    }
    socket.shutdown();
    rfcomm_channel(&lists)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPP: &str = "00001101-0000-1000-8000-00805f9b34fb";

    #[test]
    fn the_request_asks_for_the_protocols_of_one_service() {
        let uuid = uuid_bytes(SPP).unwrap();
        assert_eq!(uuid[2..4], [0x11, 0x01]);
        let pdu = request(7, &uuid, &[]);
        assert_eq!(pdu[..3], [0x06, 0x00, 0x07]);
        assert_eq!(
            usize::from(u16::from_be_bytes([pdu[3], pdu[4]])),
            pdu.len() - 5
        );
        assert_eq!(pdu[5..8], [0x35, 17, 0x1C]);
        assert_eq!(pdu[pdu.len() - 6..], [0x35, 3, 0x09, 0x00, 0x04, 0x00]);
        // A continuation goes at the end with its length.
        let next = request(8, &uuid, &[0xAA, 0xBB]);
        assert_eq!(next[next.len() - 3..], [2, 0xAA, 0xBB]);
    }

    /// A record of a serial port on channel 12: L2CAP, then RFCOMM 12.
    fn answer(transaction: u16, continuation: &[u8]) -> Vec<u8> {
        let lists = [
            0x35, 0x13, // the records
            0x35, 0x11, // one record
            0x09, 0x00, 0x04, // attribute 4
            0x35, 0x0C, // the protocol descriptor list
            0x35, 0x03, 0x19, 0x01, 0x00, // L2CAP
            0x35, 0x05, 0x19, 0x00, 0x03, 0x08, 0x0C, // RFCOMM, channel 12
        ];
        let mut pdu = vec![0x07];
        pdu.extend_from_slice(&transaction.to_be_bytes());
        let parameters = 2 + lists.len() + 1 + continuation.len();
        pdu.extend_from_slice(&u16::try_from(parameters).unwrap().to_be_bytes());
        pdu.extend_from_slice(&u16::try_from(lists.len()).unwrap().to_be_bytes());
        pdu.extend_from_slice(&lists);
        pdu.push(u8::try_from(continuation.len()).unwrap());
        pdu.extend_from_slice(continuation);
        pdu
    }

    #[test]
    fn the_channel_comes_out_of_the_answer() {
        let (lists, next) = response(&answer(3, &[]), 3).unwrap();
        assert!(next.is_empty());
        assert_eq!(rfcomm_channel(&lists), Some(12));
        // Another transaction's answer is not ours.
        assert!(response(&answer(3, &[]), 4).is_none());
        let (_, next) = response(&answer(3, &[1, 2]), 3).unwrap();
        assert_eq!(next, [1, 2]);
    }

    #[test]
    fn rfcomm_is_known_in_its_long_form_too() {
        let lists = [
            0x35, 0x16, 0x1C, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00,
            0x80, 0x5F, 0x9B, 0x34, 0xFB, 0x08, 0x05, 0x09, 0x00, 0x01,
        ];
        assert_eq!(rfcomm_channel(&lists), Some(5));
        // L2CAP alone names no channel.
        assert_eq!(
            rfcomm_channel(&[0x35, 0x05, 0x19, 0x01, 0x00, 0x08, 0x0C]),
            None
        );
        // Cut short, nothing is read.
        assert_eq!(rfcomm_channel(&[0x35, 0x05, 0x19, 0x00]), None);
    }
}
