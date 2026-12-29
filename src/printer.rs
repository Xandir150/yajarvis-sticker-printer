//! The printer dials in over a plain WebSocket. One task owns its connection and the queue.
use crate::{
    drawing::Raster,
    log::{note, request},
};
use futures_util::{SinkExt, StreamExt};
use jarvis_plugin_sdk::{Value, json};
use std::{collections::VecDeque, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    time::{Instant, sleep_until, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
    },
};

const PATH: &str = "/p3/v4/pro";
const CHUNK: usize = 2048;
const REPLY: Duration = Duration::from_secs(10);
/// The printer sends a heartbeat every 10 seconds and vanishes without closing the connection.
const SILENCE: Duration = Duration::from_secs(35);
const QUEUE: usize = 10;
/// The button is released when the voice stops coming; 10 seconds of 20 ms packets are enough.
const PAUSE: Duration = Duration::from_secs(1);
const LONGEST_VOICE: usize = 490;

/// What was said into the printer, in Opus packets.
pub type Speech = Vec<Vec<u8>>;

type Failure = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone)]
pub struct Printer {
    jobs: mpsc::Sender<Raster>,
    online: watch::Receiver<bool>,
}

impl Printer {
    pub fn start(listener: TcpListener) -> (Self, mpsc::Receiver<Speech>) {
        let (jobs, queue) = mpsc::channel(QUEUE);
        let (state, online) = watch::channel(false);
        let (speech, speeches) = mpsc::channel(2);
        tokio::spawn(run(listener, queue, state, speech));
        (Self { jobs, online }, speeches)
    }

    pub fn online(&self) -> bool {
        *self.online.borrow()
    }

    pub fn print(&self, raster: Raster) -> Result<(), String> {
        self.jobs.try_send(raster).map_err(|_| "Очередь печати заполнена: принтер давно не на связи.".into())
    }
}

async fn run(listener: TcpListener, mut jobs: mpsc::Receiver<Raster>, state: watch::Sender<bool>, speech: mpsc::Sender<Speech>) {
    let (greeted, mut links) = mpsc::channel::<Link>(4);
    let mut link: Option<Link> = None;
    let mut waiting = VecDeque::new();
    loop {
        state.send_replace(link.is_some());
        if let Some(l) = &mut link
            && let Some(raster) = waiting.pop_front()
        {
            match l.print(&raster).await {
                Ok(()) => note(format!("Принтер: напечатано, строк: {}", raster.rows)),
                Err((started, e)) => {
                    note(format!("Принтер: печать прервана: {e}"));
                    // Nothing was confirmed: the connection was already dead, so the job is still good.
                    if !started {
                        waiting.push_front(raster);
                    }
                    link = None;
                }
            }
            continue;
        }
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let (greeted, speech) = (greeted.clone(), speech.clone());
                    tokio::spawn(async move {
                        if let Ok(Ok(link)) = timeout(REPLY * 2, Link::greet(stream, speech)).await {
                            let _ = greeted.send(link).await;
                        }
                    });
                }
                // Out of descriptors, for example: do not spin.
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            },
            Some(new) = links.recv() => link = Some(new), // a reconnected printer replaces its dead connection
            job = jobs.recv(), if waiting.is_empty() => match job {
                Some(raster) => waiting.push_back(raster),
                None => return,
            },
            alive = async { link.as_mut().unwrap().listen().await }, if link.is_some() => {
                if let Err(e) = alive {
                    note(format!("Принтер: связь потеряна: {e}"));
                    link = None;
                }
            }
        }
    }
}

struct Link {
    ws: WebSocketStream<TcpStream>,
    heard: Instant,
    raw: Raw,
    voice: Option<Voice>,
    speech: mpsc::Sender<Speech>,
}

/// The printer is listening.
struct Voice {
    packets: Speech,
    heard: Instant,
}

/// Messages that are neither JSON nor the voice: only the first few are worth a line each.
#[derive(Default)]
struct Raw {
    messages: usize,
    bytes: usize,
}

impl Raw {
    fn add(&mut self, data: &[u8]) {
        self.messages += 1;
        self.bytes += data.len();
        if self.messages <= 3 {
            let start: String = data.iter().take(16).map(|b| format!("{b:02x}")).collect();
            request(format!("данные {} байт: {start}", data.len()));
        }
    }

    fn finish(&mut self) {
        if self.messages > 0 {
            request(format!("всего данных: {} сообщений, {} байт", self.messages, self.bytes));
        }
        *self = Self::default();
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.finish_voice();
        self.raw.finish();
    }
}

impl Link {
    #[allow(clippy::result_large_err)] // the signature belongs to tungstenite
    async fn greet(stream: TcpStream, speech: mpsc::Sender<Speech>) -> Result<Self, Failure> {
        let ws = accept_hdr_async(stream, |request: &Request, response: Response| {
            if request.uri().path() == PATH {
                return Ok(response);
            }
            let mut refusal = ErrorResponse::new(None);
            *refusal.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::NOT_FOUND;
            Err(refusal)
        })
        .await?;
        let mut link = Self { ws, heard: Instant::now(), raw: Raw::default(), voice: None, speech };
        let auth = link.receive().await?;
        if auth["type"] != "auth" {
            return Err("не принтер".into());
        }
        let or = |key: &str, default: Value| auth.get(key).cloned().unwrap_or(default);
        link.send(json!({
            "type": "auth", "auth_status": "success", "volume": or("volume", json!(70)),
            "device_sn": auth["device_sn"], "language": or("language", json!("en")), "print_style": 0,
            // ponytail: UTC, only the clock on the printer's screen cares; take info.timezone if it ever matters
            "time_country": {"tz_id": "UTC", "offset_hours": "0", "offset_seconds": 0, "is_dst": false},
            "density": "", "upgrade": false, "bin_url": "", "card_name": "Simple drawing",
        }))
        .await?;
        while link.receive().await?["type"] != "heart_beat" {}
        note(format!("Принтер: на связи, прошивка {}", auth["firmware_version"]));
        Ok(link)
    }

    async fn send(&mut self, message: Value) -> Result<(), Failure> {
        let mut frame = vec![0];
        frame.extend(message.to_string().into_bytes());
        Ok(self.ws.send(Message::binary(frame)).await?)
    }

    /// Next message, null when it is not JSON; heartbeats are answered on the way.
    async fn receive(&mut self) -> Result<Value, Failure> {
        loop {
            let message = self.ws.next().await.ok_or("соединение закрыто")??;
            self.heard = Instant::now();
            let data = match message {
                Message::Text(text) => text.as_bytes().to_vec(),
                Message::Binary(data) => data.to_vec(),
                Message::Close(_) => return Err("соединение закрыто".into()),
                _ => {
                    self.ws.flush().await?; // sends the pong
                    continue;
                }
            };
            let Ok(message) = serde_json::from_slice::<Value>(data.strip_prefix(&[0]).unwrap_or(&data)) else {
                match &mut self.voice {
                    Some(voice) => {
                        voice.packets.push(data);
                        voice.heard = self.heard;
                        if voice.packets.len() >= LONGEST_VOICE {
                            self.finish_voice();
                        }
                    }
                    None => self.raw.add(&data),
                }
                return Ok(Value::Null);
            };
            if message["type"] == "heart_beat" {
                self.send(json!({"type": "heart_beat", "step": "pong"})).await?;
            } else if message["type"] != "auth" && !(message["type"] == "print" && message["step"] == "received") {
                // The greeting is left out: it holds the WiFi name and the account number.
                self.raw.finish();
                request(message.to_string());
                if message["type"] == "asr" {
                    self.finish_voice();
                    if message["step"] == "start" {
                        self.voice = Some(Voice { packets: vec![], heard: self.heard });
                    }
                }
            }
            return Ok(message);
        }
    }

    fn finish_voice(&mut self) {
        if let Some(voice) = self.voice.take()
            && !voice.packets.is_empty()
        {
            request(format!("голос: {} сообщений", voice.packets.len()));
            let _ = self.speech.try_send(voice.packets);
        }
    }

    /// Idle connection. Safe to drop at any moment: a lost pong is only a missed heartbeat.
    async fn listen(&mut self) -> Result<(), Failure> {
        let deadline = self.heard + SILENCE;
        let pause = self.voice.as_ref().filter(|voice| !voice.packets.is_empty()).map(|voice| voice.heard + PAUSE);
        tokio::select! {
            message = self.receive() => message.map(drop),
            _ = sleep_until(pause.unwrap_or(deadline)), if pause.is_some() => {
                self.finish_voice();
                Ok(())
            }
            _ = sleep_until(deadline) => Err("принтер замолчал".into()),
        }
    }

    /// The error says whether the printer had confirmed any part of the picture.
    async fn print(&mut self, raster: &Raster) -> Result<(), (bool, Failure)> {
        let mut started = false;
        let result = async {
            self.send(json!({"type": "print", "step": "ready", "height": raster.rows, "print_image_type": 0, "data_from": "app"})).await?;
            for chunk in raster.bits.chunks(CHUNK) {
                self.ws.send(Message::binary([&[4], chunk].concat())).await?;
                timeout(REPLY, async {
                    loop {
                        let reply = self.receive().await?;
                        if reply["type"] == "print" && reply["step"] == "received" {
                            return Ok::<_, Failure>(());
                        }
                    }
                })
                .await
                .map_err(|_| "принтер не ответил")??;
                started = true;
            }
            self.send(json!({"type": "print", "step": "end"})).await
        }
        .await;
        result.map_err(|e: Failure| (started, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::{MaybeTlsStream, connect_async};

    type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

    async fn dial(port: u16) -> Ws {
        let (mut ws, _) = connect_async(format!("ws://127.0.0.1:{port}{PATH}")).await.unwrap();
        ws.send(Message::text(r#"{"type":"auth","device_sn":"ABC123","volume":70,"language":"en"}"#)).await.unwrap();
        let auth = ws.next().await.unwrap().unwrap().into_data();
        assert_eq!(auth[0], 0);
        let auth: Value = serde_json::from_slice(&auth[1..]).unwrap();
        assert!(auth["auth_status"] == "success" && auth["upgrade"] == false);
        ws.send(Message::text(r#"{"type":"heart_beat","step":"ping"}"#)).await.unwrap();
        ws
    }

    /// Takes one picture, or walks away after `leave_after` pieces.
    async fn take(ws: &mut Ws, leave_after: Option<usize>) -> Vec<u8> {
        let (mut got, mut pieces) = (vec![], 0);
        loop {
            let data = ws.next().await.unwrap().unwrap().into_data();
            if data[0] == 4 {
                assert!(data.len() <= CHUNK + 1);
                got.extend(&data[1..]);
                if leave_after == Some(pieces) {
                    return got;
                }
                pieces += 1;
                // a heartbeat may come at any moment
                ws.send(Message::text(r#"{"type":"heart_beat","step":"ping"}"#)).await.unwrap();
                // so may the voice from its microphone
                ws.send(Message::binary(vec![1, 0xf8, 0xff, 0xfe])).await.unwrap();
                ws.send(Message::text(r#"{"type":"button","step":"start"}"#)).await.unwrap();
                ws.send(Message::text(r#"{"type":"print","step":"received"}"#)).await.unwrap();
            } else if serde_json::from_slice::<Value>(&data[1..]).unwrap()["step"] == "end" {
                return got;
            }
        }
    }

    #[tokio::test]
    async fn prints_each_picture_once_across_reconnects() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (printer, mut speeches) = Printer::start(listener);
        let picture = |n: u8| Raster { rows: 100, bits: (0..4800).map(|i| (i % 251) as u8 ^ n).collect() };

        assert!(connect_async(format!("ws://127.0.0.1:{port}/other")).await.is_err());

        printer.print(picture(1)).unwrap(); // queued before the printer shows up
        assert!(!printer.online());
        let mut old = dial(port).await;
        assert_eq!(take(&mut old, None).await, picture(1).bits);
        assert!(printer.online());

        printer.print(picture(2)).unwrap();
        take(&mut old, Some(0)).await; // gone before confirming anything: printed again
        drop(old);
        let mut new = dial(port).await;
        assert_eq!(take(&mut new, None).await, picture(2).bits);

        printer.print(picture(3)).unwrap();
        printer.print(picture(4)).unwrap();
        take(&mut new, Some(1)).await; // gone halfway: not repeated, the next one follows
        drop(new);
        let mut last = dial(port).await;
        assert_eq!(take(&mut last, None).await, picture(4).bits);

        let voice = crate::speech::tests::voice();
        for ending in [Some(r#"{"type":"asr","step":"end"}"#), None] {
            last.send(Message::text(r#"{"type":"asr","step":"start","style":0,"task_id":""}"#)).await.unwrap();
            for packet in &voice {
                last.send(Message::binary(packet.clone())).await.unwrap();
            }
            if let Some(ending) = ending {
                last.send(Message::text(ending)).await.unwrap();
            }
            assert_eq!(speeches.recv().await.unwrap(), voice);
        }

        assert!(!crate::log::requests().contains("ABC123"));
    }
}
