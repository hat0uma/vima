use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
    mpsc::{self, Sender},
};
use std::thread;
use std::time::Duration;

use super::codec::{RpcMessage, read_message, write_message};
use super::transport::{ChildGuard, RpcStream, TransportInfo};
use rmpv::Value;

#[derive(Debug, PartialEq)]
pub enum RpcIncoming {
    Notification {
        generation: u64,
        method: String,
        params: Vec<Value>,
    },
    Request {
        generation: u64,
        msgid: u32,
        method: String,
        params: Vec<Value>,
    },
    Closed {
        generation: u64,
        error: Option<String>,
    },
}

const CLOSED: &str = "channel closed";
type Reply = Result<Value, Value>;

struct Outgoing {
    message: RpcMessage,
    flushed: Option<Sender<Result<(), String>>>,
}

struct Channel {
    outgoing: Option<Sender<Outgoing>>,
    pending: HashMap<u32, Sender<Reply>>,
}

impl Channel {
    // Registration and closing share a lock. A caller racing EOF either sees
    // a closed channel or is included in this drain, never stranded between.
    fn close(&mut self) {
        self.outgoing.take();
        for (_, waiter) in self.pending.drain() {
            let _ = waiter.send(Err(CLOSED.into()));
        }
    }

    fn send(
        &mut self,
        message: RpcMessage,
        flushed: Option<Sender<Result<(), String>>>,
    ) -> Result<(), String> {
        let sender = self.outgoing.as_ref().ok_or(CLOSED)?;
        if sender.send(Outgoing { message, flushed }).is_err() {
            self.close();
            return Err(CLOSED.into());
        }
        Ok(())
    }
}

pub struct RpcClient {
    pub generation: u64,
    pub info: TransportInfo,
    next_id: AtomicU32,
    channel: Arc<Mutex<Channel>>,
    child: Mutex<Option<ChildGuard>>,
    socket: Option<TcpStream>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

impl RpcClient {
    pub fn new(stream: RpcStream, generation: u64, incoming: Sender<RpcIncoming>) -> Self {
        let RpcStream {
            reader,
            mut writer,
            child,
            info,
            socket,
            stopped,
        } = stream;
        let (tx, rx) = mpsc::channel::<Outgoing>();
        let channel = Arc::new(Mutex::new(Channel {
            outgoing: Some(tx),
            pending: HashMap::new(),
        }));

        // Keep blocking I/O outside the pending map lock. Even a stalled write
        // cannot delay a response timeout or the reader's disconnect handling.
        let output = channel.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            while let Ok(Outgoing { message, flushed }) = rx.recv() {
                if output.lock().unwrap().outgoing.is_none() {
                    break;
                }
                bytes.clear();
                let result = write_message(&mut bytes, &message)
                    .and_then(|()| writer.write_all(&bytes))
                    .and_then(|()| writer.flush());
                if let Some(tx) = flushed {
                    let _ = tx.send(result.as_ref().map(|_| ()).map_err(|e| e.to_string()));
                }
                if let Err(error) = result {
                    log::debug!("RPC write failed: {error}");
                    output.lock().unwrap().close();
                    break;
                }
            }
        });

        let input = channel.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            let error = loop {
                let event = match read_message(&mut reader) {
                    Ok(Some(RpcMessage::Response {
                        msgid,
                        error,
                        result,
                    })) => {
                        if let Some(waiter) = input.lock().unwrap().pending.remove(&msgid) {
                            let _ = waiter.send(if error.is_nil() {
                                Ok(result)
                            } else {
                                Err(error)
                            });
                        }
                        continue;
                    }
                    Ok(Some(RpcMessage::Notification { method, params })) => {
                        RpcIncoming::Notification {
                            generation,
                            method,
                            params,
                        }
                    }
                    Ok(Some(RpcMessage::Request {
                        msgid,
                        method,
                        params,
                    })) => RpcIncoming::Request {
                        generation,
                        msgid,
                        method,
                        params,
                    },
                    Ok(None) => break None,
                    Err(error) => break Some(error.to_string()),
                };
                if incoming.send(event).is_err() {
                    break None;
                }
            };
            input.lock().unwrap().close();
            // The reader is the only producer of Closed, including on restart.
            let _ = incoming.send(RpcIncoming::Closed { generation, error });
        });

        Self {
            generation,
            info,
            next_id: AtomicU32::new(1),
            channel,
            child: Mutex::new(child),
            socket,
            stopped,
        }
    }

    pub fn call(
        &self,
        method: &str,
        params: Vec<Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let (tx, rx) = mpsc::channel();
        let msgid = {
            let mut channel = self.channel.lock().unwrap();
            let msgid = self.next_id.fetch_add(1, Ordering::Relaxed);
            channel.send(
                RpcMessage::Request {
                    msgid,
                    method: method.into(),
                    params,
                },
                None,
            )?;
            channel.pending.insert(msgid, tx);
            msgid
        };
        match rx.recv_timeout(timeout) {
            Ok(reply) => reply.map_err(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
            }),
            Err(e) => {
                self.channel.lock().unwrap().pending.remove(&msgid);
                Err(match e {
                    mpsc::RecvTimeoutError::Timeout => format!("{method} timed out"),
                    mpsc::RecvTimeoutError::Disconnected => CLOSED.into(),
                })
            }
        }
    }

    /// Queue a notification without blocking the caller on transport I/O.
    pub fn notify(&self, method: &str, params: Vec<Value>) -> Result<(), String> {
        self.channel.lock().unwrap().send(
            RpcMessage::Notification {
                method: method.into(),
                params,
            },
            None,
        )
    }

    pub fn respond(&self, msgid: u32, error: Value, result: Value) -> Result<(), String> {
        self.channel.lock().unwrap().send(
            RpcMessage::Response {
                msgid,
                error,
                result,
            },
            None,
        )
    }

    /// Wait only for the transport flush (NFR-4), never for Neovim startup.
    pub fn send_ui_attach(
        &self,
        width: u32,
        height: u32,
        options: Vec<(Value, Value)>,
    ) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.channel.lock().unwrap().send(
            RpcMessage::Notification {
                method: "nvim_ui_attach".into(),
                params: vec![width.into(), height.into(), Value::Map(options)],
            },
            Some(tx),
        )?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|e| format!("nvim_ui_attach: {e}"))?
    }

    /// Undo a local Neovim's startup priority boost; idempotent, and a no-op
    /// for transports without a spawned child. Returns whether it restored.
    pub fn restore_normal_priority(&self) -> bool {
        self.child
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(ChildGuard::restore_normal_priority)
    }

    pub fn shutdown(&self) {
        self.channel.lock().unwrap().close();
        self.stopped.store(true, Ordering::Release);
        if let Some(socket) = &self.socket {
            let _ = socket.shutdown(Shutdown::Both);
        }
        self.child.lock().unwrap().take();
    }
}

impl Drop for RpcClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::ConnectionTarget, rpc::connect};
    use std::net::TcpListener;

    fn pair() -> (Arc<RpcClient>, mpsc::Receiver<RpcIncoming>, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = connect(
            &ConnectionTarget::Address(listener.local_addr().unwrap().to_string()),
            None,
            None,
            None,
        )
        .unwrap();
        let (peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let (tx, rx) = mpsc::channel();
        (Arc::new(RpcClient::new(stream, 7, tx)), rx, peer)
    }

    #[test]
    fn eof_wakes_all_callers_after_ordered_delivery() {
        let (client, rx, mut peer) = pair();
        let mut calls = Vec::new();
        for _ in 0..3 {
            let c = client.clone();
            calls.push(thread::spawn(move || {
                c.call("blocked", vec![], Duration::from_secs(30))
            }));
            assert!(matches!(
                read_message(&mut peer).unwrap(),
                Some(RpcMessage::Request { .. })
            ));
        }
        for method in ["redraw", "restart"] {
            write_message(
                &mut peer,
                &RpcMessage::Notification {
                    method: method.into(),
                    params: vec![],
                },
            )
            .unwrap();
        }
        drop(peer);
        for expected in ["redraw", "restart"] {
            assert!(
                matches!(rx.recv_timeout(Duration::from_secs(2)), Ok(RpcIncoming::Notification {generation:7, method, ..}) if method == expected)
            );
        }
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            RpcIncoming::Closed {
                generation: 7,
                error: None
            }
        );
        for call in calls {
            assert_eq!(call.join().unwrap(), Err(CLOSED.into()));
        }
        assert_eq!(
            client.call("late", vec![], Duration::ZERO),
            Err(CLOSED.into())
        );
    }

    #[test]
    fn out_of_order_responses_route_by_id() {
        let (client, _rx, mut peer) = pair();
        let mut request = |method: &'static str| {
            let c = client.clone();
            let call = thread::spawn(move || c.call(method, vec![], Duration::from_secs(3)));
            let Some(RpcMessage::Request { msgid, .. }) = read_message(&mut peer).unwrap() else {
                panic!("expected request")
            };
            (msgid, call)
        };
        let (a, first) = request("first");
        let (b, second) = request("second");
        assert!(a < b);
        write_message(
            &mut peer,
            &RpcMessage::Response {
                msgid: b,
                error: "rejected".into(),
                result: Value::Nil,
            },
        )
        .unwrap();
        write_message(
            &mut peer,
            &RpcMessage::Response {
                msgid: a,
                error: Value::Nil,
                result: 42.into(),
            },
        )
        .unwrap();
        assert_eq!(first.join().unwrap(), Ok(42.into()));
        assert_eq!(second.join().unwrap(), Err("rejected".into()));
    }

    #[test]
    fn server_request_and_timeout_cleanup() {
        let (client, rx, mut peer) = pair();
        assert!(
            client
                .call("slow", vec![], Duration::from_millis(5))
                .unwrap_err()
                .contains("timed out")
        );
        assert!(client.channel.lock().unwrap().pending.is_empty());
        read_message(&mut peer).unwrap();
        write_message(
            &mut peer,
            &RpcMessage::Request {
                msgid: 9,
                method: "lua".into(),
                params: vec![],
            },
        )
        .unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(RpcIncoming::Request {
                generation: 7,
                msgid: 9,
                ..
            })
        ));
        client.respond(9, Value::Nil, true.into()).unwrap();
        assert_eq!(
            read_message(&mut peer).unwrap(),
            Some(RpcMessage::Response {
                msgid: 9,
                error: Value::Nil,
                result: true.into()
            })
        );
        client.shutdown();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(RpcIncoming::Closed { .. })
        ));
    }
}
