//! The makers' own channels to connected headphones: Apple's accessory
//! protocol to AirPods and Beats (L2CAP), and the serial ports (RFCOMM) of
//! Sony, Bose, Samsung, Nothing, Soundcore and the other makers the core
//! knows. The core recognises the maker, says which channel to open, builds
//! and reads the packets (`btmanage_core::vendor`); this opens the channels
//! with the kernel's sockets, carries the bytes and calls the core's tick, as
//! the Android and Windows applications do. Linux opens an L2CAP channel for
//! any program, so AirPods work here as they do on Android.
//!
//! The makers that speak over Bluetooth LE (some Baseus, QCY and Skullcandy
//! models) are not reached yet: GATT goes through BlueZ, not a socket.
//!
//! Not run on Linux yet.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use btmanage_core::vendor::Transport;

use crate::bluez::Found;
use crate::btsocket::Socket;
use crate::{SharedHub, lock, now_ms, sdp};

/// A channel that failed is tried again after this long, a few times, and
/// then not until the device connects anew.
const RETRY_MS: u64 = 10 * 60 * 1000;
const MAX_TRIES: u32 = 3;
/// Between the packets the core asks to send at once.
const PACKET_GAP: Duration = Duration::from_millis(200);
/// How often the core's sessions are given the time.
const TICK: Duration = Duration::from_secs(1);

#[derive(Default)]
struct State {
    open: HashMap<String, Arc<Socket>>,
    opening: HashSet<String>,
    /// Failed attempts and when the last was, by device.
    failures: HashMap<String, (u32, u64)>,
    /// Devices whose maker the core does not know, or whose channel this
    /// cannot open, until they connect anew.
    skipped: HashSet<String>,
}

/// The channels to the connected headphones, by device identifier.
#[derive(Clone, Default)]
pub struct Links(Arc<Mutex<State>>);

/// A device a channel may be opened to: paired, connected, with an address.
fn target(found: &Found) -> Option<(String, u64)> {
    if !(found.paired && found.device.connected) {
        return None;
    }
    Some((found.device.id.clone(), found.device.address?))
}

impl Links {
    /// Opens a channel to every connected device whose maker the core knows,
    /// in the background, and closes those of devices that went away.
    pub fn keep(&self, hub: &SharedHub, found: &[Found]) {
        let wanted: HashMap<String, u64> = found.iter().filter_map(target).collect();
        let now = now_ms();
        let mut state = lock(&self.0);
        let mut gone = Vec::new();
        state.open.retain(|id, socket| {
            let keep = wanted.contains_key(id);
            if !keep {
                socket.shutdown();
                gone.push(id.clone());
            }
            keep
        });
        // A device that went away starts afresh when it comes back.
        state.failures.retain(|id, _| wanted.contains_key(id));
        state.skipped.retain(|id| wanted.contains_key(id));

        for (id, address) in wanted {
            if state.open.contains_key(&id)
                || state.opening.contains(&id)
                || state.skipped.contains(&id)
            {
                continue;
            }
            let resting = state.failures.get(&id).is_some_and(|&(tries, at)| {
                tries >= MAX_TRIES || now.saturating_sub(at) < RETRY_MS
            });
            if resting {
                continue;
            }
            let Some(opening) = lock(hub).vendor_open(&id, now) else {
                state.skipped.insert(id);
                continue;
            };
            if matches!(opening.transport, Transport::Gatt { .. }) {
                lock(hub).vendor_close(&id, now);
                state.skipped.insert(id);
                continue;
            }
            state.opening.insert(id.clone());
            let links = self.clone();
            let hub = Arc::clone(hub);
            std::thread::spawn(move || {
                links.open(&hub, &id, address, &opening.transport, &opening.send);
            });
        }
        drop(state);

        let mut hub = lock(hub);
        for id in gone {
            hub.vendor_close(&id, now);
        }
    }

    /// Opens the channel, starts reading it and giving the session the time,
    /// then sends what the session opens with.
    fn open(
        &self,
        hub: &SharedHub,
        id: &str,
        address: u64,
        transport: &Transport,
        send: &[Vec<u8>],
    ) {
        let socket = match connect(address, transport) {
            Ok(socket) => Arc::new(socket),
            Err(error) => {
                eprintln!("btmanage: the maker's channel to {id}: {error}");
                lock(hub).vendor_close(id, now_ms());
                self.failed(id);
                return;
            }
        };
        {
            let mut state = lock(&self.0);
            state.opening.remove(id);
            state.failures.remove(id);
            state.open.insert(id.to_owned(), Arc::clone(&socket));
        }

        for work in [Self::read, Self::tick] {
            let links = self.clone();
            let hub = Arc::clone(hub);
            let id = id.to_owned();
            let socket = Arc::clone(&socket);
            std::thread::spawn(move || work(&links, &hub, &id, &socket));
        }

        send_all(&socket, send);
    }

    fn failed(&self, id: &str) {
        let mut state = lock(&self.0);
        state.opening.remove(id);
        let entry = state.failures.entry(id.to_owned()).or_insert((0, 0));
        entry.0 += 1;
        entry.1 = now_ms();
    }

    /// Whether `socket` is still the open channel of the device.
    fn current(&self, id: &str, socket: &Arc<Socket>) -> bool {
        lock(&self.0)
            .open
            .get(id)
            .is_some_and(|open| Arc::ptr_eq(open, socket))
    }

    /// Hands everything that comes to the core, and sends its answers, until
    /// the channel closes.
    fn read(&self, hub: &SharedHub, id: &str, socket: &Arc<Socket>) {
        let mut buffer = [0u8; 1024];
        while let Ok(length) = socket.recv(&mut buffer) {
            if length == 0 {
                break;
            }
            let answer = lock(hub).vendor_receive(id, &buffer[..length], now_ms());
            send_all(socket, &answer.send);
        }
        let mine = {
            let mut state = lock(&self.0);
            let mine = state
                .open
                .get(id)
                .is_some_and(|open| Arc::ptr_eq(open, socket));
            if mine {
                state.open.remove(id);
            }
            mine
        };
        if mine {
            lock(hub).vendor_close(id, now_ms());
        }
    }

    /// Gives the session the time, for what it repeats or asks again.
    fn tick(&self, hub: &SharedHub, id: &str, socket: &Arc<Socket>) {
        loop {
            std::thread::sleep(TICK);
            if !self.current(id, socket) {
                return;
            }
            let due = lock(hub).vendor_tick(id, now_ms());
            send_all(socket, &due);
        }
    }

    /// Changes a setting of a device over its maker's protocol. False when
    /// its channel is not open or the device did not take the bytes.
    pub fn set(&self, hub: &SharedHub, id: &str, key: &str, value: i32) -> bool {
        let Some(socket) = lock(&self.0).open.get(id).cloned() else {
            return false;
        };
        let update = lock(hub).vendor_set(id, key, value, now_ms());
        !update.send.is_empty() && send_all(&socket, &update.send)
    }
}

/// Opens the channel the core named: an L2CAP channel by its PSM, or a serial
/// port by the channel the device's SDP record gives, else the core's guess.
fn connect(address: u64, transport: &Transport) -> io::Result<Socket> {
    match transport {
        Transport::L2cap { psm, .. } => Socket::l2cap(address, *psm),
        Transport::Rfcomm { uuid, channel, .. } => {
            let channel = sdp::find_channel(address, uuid)
                .or(*channel)
                .ok_or_else(|| io::Error::other(format!("no serial port {uuid} in the record")))?;
            Socket::rfcomm(address, channel)
        }
        Transport::Gatt { .. } => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Bluetooth LE makers are not reached on Linux yet",
        )),
    }
}

/// Sends packets in order, a little apart. False when one did not go out.
fn send_all(socket: &Socket, packets: &[Vec<u8>]) -> bool {
    for (index, packet) in packets.iter().enumerate() {
        if index > 0 {
            std::thread::sleep(PACKET_GAP);
        }
        if let Err(error) = socket.send(packet) {
            eprintln!("btmanage: the maker's channel: {error}");
            socket.shutdown();
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use btmanage_core::SystemDevice;

    #[test]
    fn only_connected_paired_devices_are_wanted() {
        let mut found = Found {
            paired: true,
            device: SystemDevice {
                id: "80:AF:19:19:B4:77".into(),
                address: Some(0x80AF_1919_B477),
                connected: true,
                ..SystemDevice::default()
            },
            ..Found::default()
        };
        assert_eq!(
            target(&found),
            Some(("80:AF:19:19:B4:77".to_owned(), 0x80AF_1919_B477))
        );
        found.device.connected = false;
        assert_eq!(target(&found), None);
        found.device.connected = true;
        found.paired = false;
        assert_eq!(target(&found), None);
    }

    #[test]
    fn a_session_opens_for_airpods() {
        let mut hub = btmanage_core::Hub::new();
        let pods = SystemDevice {
            id: "80:AF:19:19:B4:77".into(),
            name: "AirPods Pro".into(),
            address: Some(0x80AF_1919_B477),
            connected: true,
            uuids: vec!["74ec2172-0bad-4d01-8f77-997b2be0722a".into()],
            ..SystemDevice::default()
        };
        hub.set_system_devices(vec![pods], 1_000);
        let opening = hub.vendor_open("80:AF:19:19:B4:77", 1_000).unwrap();
        assert!(matches!(
            opening.transport,
            Transport::L2cap { psm: 0x1001, .. }
        ));
        assert!(!opening.send.is_empty());
    }
}
