use rmpv::{Value, decode::read_value, encode::write_value};
use std::io::{self, Read, Write};

#[derive(Clone, Debug, PartialEq)]
pub enum RpcMessage {
    Request {
        msgid: u32,
        method: String,
        params: Vec<Value>,
    },
    Response {
        msgid: u32,
        error: Value,
        result: Value,
    },
    Notification {
        method: String,
        params: Vec<Value>,
    },
}

pub fn write_message<W: Write>(writer: &mut W, message: &RpcMessage) -> io::Result<()> {
    let fields = match message {
        RpcMessage::Request {
            msgid,
            method,
            params,
        } => vec![
            0.into(),
            (*msgid).into(),
            method.as_str().into(),
            Value::Array(params.clone()),
        ],
        RpcMessage::Response {
            msgid,
            error,
            result,
        } => vec![1.into(), (*msgid).into(), error.clone(), result.clone()],
        RpcMessage::Notification { method, params } => vec![
            2.into(),
            method.as_str().into(),
            Value::Array(params.clone()),
        ],
    };
    write_value(writer, &Value::Array(fields)).map_err(Into::into)
}

fn parse_frame(frame: Value) -> Option<RpcMessage> {
    let Value::Array(fields) = frame else {
        return None;
    };
    let mut fields = fields.into_iter();
    let tag = fields.next()?.as_u64()?;
    let id = |v: Value| u32::try_from(v.as_u64()?).ok();
    let message = match (tag, fields.len()) {
        (1, 3) => RpcMessage::Response {
            msgid: id(fields.next()?)?,
            error: fields.next()?,
            result: fields.next()?,
        },
        (0, 3) | (2, 2) => {
            let msgid = if tag == 0 {
                Some(id(fields.next()?)?)
            } else {
                None
            };
            let method = fields.next()?.as_str()?.to_owned();
            let Value::Array(params) = fields.next()? else {
                return None;
            };
            match msgid {
                Some(msgid) => RpcMessage::Request {
                    msgid,
                    method,
                    params,
                },
                None => RpcMessage::Notification { method, params },
            }
        }
        _ => return None,
    };
    Some(message)
}

/// Only EOF between complete frames is a clean disconnect.
pub fn read_message<R: Read>(reader: &mut R) -> io::Result<Option<RpcMessage>> {
    let mut marker = [0];
    match reader.read_exact(&mut marker) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        result => result?,
    }
    let frame = read_value(&mut marker.as_slice().chain(reader))?;
    parse_frame(frame)
        .map(Some)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid msgpack-RPC frame"))
}

pub fn decode_nvim_ext_id(val: &Value) -> Option<i64> {
    match val {
        Value::Ext(0..=2, payload) => {
            let mut bytes = payload.as_slice();
            let id = read_value(&mut bytes).ok()?.as_i64()?;
            bytes.is_empty().then_some(id)
        }
        _ => val.as_i64(),
    }
}

pub fn encode_win_handle(winid: i64) -> Value {
    let mut payload = Vec::new();
    write_value(&mut payload, &winid.into()).expect("writing an integer to Vec");
    Value::Ext(1, payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_frames_and_eof() {
        let frames = [
            RpcMessage::Request {
                msgid: u32::MAX,
                method: "input".into(),
                params: vec!["あ".into()],
            },
            RpcMessage::Response {
                msgid: 42,
                error: Value::Nil,
                result: encode_win_handle(1001),
            },
            RpcMessage::Notification {
                method: "redraw".into(),
                params: vec![],
            },
        ];
        let mut bytes = Vec::new();
        for frame in &frames {
            write_message(&mut bytes, frame).unwrap();
        }
        let mut input = bytes.as_slice();
        for frame in frames {
            assert_eq!(read_message(&mut input).unwrap(), Some(frame));
        }
        assert_eq!(read_message(&mut input).unwrap(), None);
    }

    #[test]
    fn malformed_and_truncated_frames_are_not_eof() {
        for mut frame in [
            &[0x93u8, 2, 0xa1, b'x'][..],
            &[0x90],
            &[0x93, 2, 0, 0x90],
            &[0x94, 1, 0xff, 0, 0],
        ] {
            assert!(read_message(&mut frame).is_err());
        }
    }

    #[test]
    fn handles_are_nested_msgpack_integers() {
        assert_eq!(decode_nvim_ext_id(&1000.into()), Some(1000));
        for kind in 0..=2 {
            assert_eq!(
                decode_nvim_ext_id(&Value::Ext(kind, vec![0xcd, 3, 0xe8])),
                Some(1000)
            );
        }
        assert_eq!(
            decode_nvim_ext_id(&encode_win_handle(i64::MAX)),
            Some(i64::MAX)
        );
        for bytes in [vec![], vec![0xcd], vec![1, 2], vec![0xc0]] {
            assert_eq!(decode_nvim_ext_id(&Value::Ext(1, bytes)), None);
        }
    }
}
