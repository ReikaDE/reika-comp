// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The messages between `reika-session` and `reika-comp`. Both repositories
//! have this file, and it must be the same in both: change `VERSION` with
//! any change to the format or the messages.
//!
//! They go over a `SOCK_SEQPACKET` socket pair, so each packet is one
//! message: the version, the kind, the number of fields (16 bits, little
//! endian), and the fields, each ending in a zero byte. Fields may hold any
//! other byte: values of variables may not be UTF-8.

pub const VERSION: u8 = 2;
/// The longest message.
pub const MAX: usize = 64 * 1024;

const ENVIRONMENT: u8 = 1;
const OPEN: u8 = 2;
const GONE: u8 = 3;
const LOGOUT: u8 = 4;
const LOCKED: u8 = 5;
const CLOSE_WINDOWS: u8 = 16;
const CANCEL: u8 = 17;
const SHOW: u8 = 18;
const LOCK: u8 = 19;

/// A variable, and its value or that it is unset.
pub type Variable = (Vec<u8>, Option<Vec<u8>>);

/// From the compositor. `id` is the one from `Request::CloseWindows`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// What programs get, sent once: the compositor is ready.
    Environment(Vec<Variable>),
    /// These windows are still open (their names).
    Open {
        id: u32,
        locked: bool,
        names: Vec<Vec<u8>>,
    },
    /// Every window is gone.
    Gone { id: u32 },
    /// The user pressed the keys that log out.
    Logout,
    /// The session is locked, after `Request::Lock` with this `id` (or a
    /// later one): every output shows the lock, or the lock program died.
    Locked { id: u32 },
}

/// From the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Ask every window to close.
    CloseWindows { id: u32 },
    /// Go on as before.
    Cancel { id: u32 },
    /// Show a window that is still open, once.
    Show { id: u32 },
    /// Lock the session, as the lock keys do, unless it is locked; then
    /// answer `Event::Locked`.
    Lock { id: u32 },
}

fn encode(kind: u8, fields: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let count = u16::try_from(fields.len()).map_err(|_| "too many fields")?;
    let mut message = vec![VERSION, kind];
    message.extend(count.to_le_bytes());
    for field in fields {
        if field.contains(&0) {
            return Err("a field with a zero byte".into());
        }
        message.extend(field);
        message.push(0);
    }
    if message.len() > MAX {
        return Err("too long".into());
    }
    Ok(message)
}

fn decode(message: &[u8]) -> Result<(u8, Vec<Vec<u8>>), String> {
    if message.len() > MAX {
        return Err("too long".into());
    }
    let [version, rest @ ..] = message else {
        return Err("empty".into());
    };
    if *version != VERSION {
        return Err(format!("version {version}, not {VERSION}"));
    }
    let [kind, low, high, body @ ..] = rest else {
        return Err("cut off".into());
    };
    let count = usize::from(u16::from_le_bytes([*low, *high]));
    let mut fields: Vec<Vec<u8>> = body.split(|b| *b == 0).map(<[u8]>::to_vec).collect();
    // What follows the last zero byte: nothing, unless it is cut off.
    if fields.pop().is_some_and(|rest| !rest.is_empty()) || fields.len() != count {
        return Err("cut off".into());
    }
    Ok((*kind, fields))
}

fn number(field: &[u8]) -> Result<u32, String> {
    let text = std::str::from_utf8(field).map_err(|_| "a bad number")?;
    text.parse().map_err(|_| "a bad number".into())
}

fn only_id(fields: &[Vec<u8>]) -> Result<u32, String> {
    match fields {
        [id] => number(id),
        _ => Err("the wrong number of fields".into()),
    }
}

impl Event {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        match self {
            Event::Environment(variables) => {
                let mut fields = Vec::new();
                for (name, value) in variables {
                    if name.is_empty() || name.contains(&b'=') {
                        return Err("a bad variable name".into());
                    }
                    let mut field = name.clone();
                    if let Some(value) = value {
                        field.push(b'=');
                        field.extend(value);
                    }
                    fields.push(field);
                }
                encode(ENVIRONMENT, &fields)
            }
            Event::Open { id, locked, names } => {
                let mut fields = vec![id.to_string().into(), vec![b'0' + u8::from(*locked)]];
                fields.extend(names.iter().cloned());
                encode(OPEN, &fields)
            }
            Event::Gone { id } => encode(GONE, &[id.to_string().into()]),
            Event::Logout => encode(LOGOUT, &[]),
            Event::Locked { id } => encode(LOCKED, &[id.to_string().into()]),
        }
    }

    pub fn decode(message: &[u8]) -> Result<Event, String> {
        let (kind, fields) = decode(message)?;
        match (kind, fields.as_slice()) {
            (ENVIRONMENT, fields) => {
                let mut variables = Vec::new();
                for field in fields {
                    let mut parts = field.splitn(2, |b| *b == b'=');
                    let name = parts.next().unwrap_or_default().to_vec();
                    if name.is_empty() {
                        return Err("a bad variable name".into());
                    }
                    variables.push((name, parts.next().map(<[u8]>::to_vec)));
                }
                Ok(Event::Environment(variables))
            }
            (OPEN, [id, locked, names @ ..]) => Ok(Event::Open {
                id: number(id)?,
                locked: match locked.as_slice() {
                    b"0" => false,
                    b"1" => true,
                    _ => return Err("a bad lock state".into()),
                },
                names: names.to_vec(),
            }),
            (GONE, fields) => Ok(Event::Gone { id: only_id(fields)? }),
            (LOGOUT, []) => Ok(Event::Logout),
            (LOCKED, fields) => Ok(Event::Locked { id: only_id(fields)? }),
            (OPEN | LOGOUT, _) => Err("the wrong number of fields".into()),
            _ => Err(format!("unknown kind {kind}")),
        }
    }
}

impl Request {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let (kind, id) = match self {
            Request::CloseWindows { id } => (CLOSE_WINDOWS, id),
            Request::Cancel { id } => (CANCEL, id),
            Request::Show { id } => (SHOW, id),
            Request::Lock { id } => (LOCK, id),
        };
        encode(kind, &[id.to_string().into()])
    }

    pub fn decode(message: &[u8]) -> Result<Request, String> {
        let (kind, fields) = decode(message)?;
        match kind {
            CLOSE_WINDOWS => Ok(Request::CloseWindows {
                id: only_id(&fields)?,
            }),
            CANCEL => Ok(Request::Cancel {
                id: only_id(&fields)?,
            }),
            SHOW => Ok(Request::Show {
                id: only_id(&fields)?,
            }),
            LOCK => Ok(Request::Lock {
                id: only_id(&fields)?,
            }),
            _ => Err(format!("unknown kind {kind}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_come_back_the_same() {
        let events = [
            Event::Environment(vec![]),
            Event::Environment(vec![
                (b"EMPTY".to_vec(), Some(vec![])),
                (b"UNSET".to_vec(), None),
                (b"ODD".to_vec(), Some(b"a=b\n\"c\" '%' $d \xff".to_vec())),
            ]),
            Event::Open {
                id: 7,
                locked: true,
                names: vec![b"caf\xc3\xa9".to_vec(), vec![]],
            },
            Event::Gone { id: u32::MAX },
            Event::Logout,
            Event::Locked { id: 4 },
        ];
        for event in events {
            assert_eq!(Event::decode(&event.encode().unwrap()), Ok(event));
        }
        for request in [
            Request::CloseWindows { id: 1 },
            Request::Cancel { id: 2 },
            Request::Show { id: 3 },
            Request::Lock { id: 4 },
        ] {
            assert_eq!(Request::decode(&request.encode().unwrap()), Ok(request));
        }
    }

    /// Fixed bytes: the other repository has the same test.
    #[test]
    fn the_format_stays_the_same() {
        let event = Event::Environment(vec![(b"A".to_vec(), Some(b"1".to_vec())), (b"B".to_vec(), None)]);
        assert_eq!(event.encode().unwrap(), b"\x02\x01\x02\x00A=1\0B\0");
        let open = Event::Open {
            id: 12,
            locked: false,
            names: vec![b"x".to_vec()],
        };
        assert_eq!(open.encode().unwrap(), b"\x02\x02\x03\x0012\x000\0x\0");
        assert_eq!(Event::Gone { id: 1 }.encode().unwrap(), b"\x02\x03\x01\x001\0");
        assert_eq!(Event::Logout.encode().unwrap(), b"\x02\x04\x00\x00");
        let close = Request::CloseWindows { id: 1 };
        assert_eq!(close.encode().unwrap(), b"\x02\x10\x01\x001\0");
        assert_eq!(
            Request::Cancel { id: 1 }.encode().unwrap(),
            b"\x02\x11\x01\x001\0"
        );
        assert_eq!(Request::Show { id: 1 }.encode().unwrap(), b"\x02\x12\x01\x001\0");
        assert_eq!(Request::Lock { id: 1 }.encode().unwrap(), b"\x02\x13\x01\x001\0");
        assert_eq!(Event::Locked { id: 1 }.encode().unwrap(), b"\x02\x05\x01\x001\0");
    }

    #[test]
    fn bad_messages_are_errors() {
        let good = Event::Environment(vec![(b"A".to_vec(), Some(b"1".to_vec()))])
            .encode()
            .unwrap();
        for end in 0..good.len() {
            assert!(Event::decode(&good[..end]).is_err(), "cut off at {end}");
        }
        let mut longer = good.clone();
        longer.extend(b"B=2\0");
        assert!(Event::decode(&longer).is_err(), "more fields than it says");
        let mut other = good.clone();
        other[0] = VERSION + 1;
        assert!(Event::decode(&other).is_err(), "another version");
        assert!(Event::decode(&vec![VERSION; MAX + 1]).is_err(), "too long");
        for bad in [
            &b"\x02\x63\x00\x00"[..],
            b"\x02\x03\x00\x00",
            b"\x02\x03\x01\x00x\0",
            b"\x02\x03\x01\x00-1\0",
            b"\x02\x04\x01\x00x\0",
            b"\x02\x02\x02\x001\x002\0",
            b"\x02\x01\x01\x00=x\0",
        ] {
            assert!(Event::decode(bad).is_err(), "{bad:?}");
        }
        assert!(Request::decode(b"\x02\x10\x02\x001\x002\0").is_err());
        assert!(Request::decode(&good).is_err(), "an event is no request");
        let long = Event::Environment(vec![(b"A".to_vec(), Some(vec![b'x'; MAX]))]);
        assert!(long.encode().is_err());
        let zero = Event::Environment(vec![(b"A".to_vec(), Some(vec![0]))]);
        assert!(zero.encode().is_err());
    }
}
