//! YaJarvis plugin: finds a picture on the web, a Q15/Q16 sticker printer prints it over WiFi.
mod drawing;
mod log;
mod pictures;
mod printer;
mod prompts;
mod speech;

use drawing::Renderer;
use jarvis_plugin_sdk::{Map, Plugin, Response, Value, json, process};
use pictures::Pictures;
use printer::{Printer, Speech};
use prompts::Prompts;
use std::{sync::{Arc, RwLock}, time::Duration};

const PORT: u16 = 8899;
const TOOL: &str = "print_sticker";
/// A search and a download take 2-5 seconds; the core gives a tool 15.
const PATIENCE: Duration = Duration::from_secs(9);

struct Studio {
    renderer: Renderer,
    pictures: Pictures,
    printer: Printer,
    prompts: RwLock<Prompts>,
}

impl Studio {
    fn prompts(&self) -> Prompts {
        self.prompts.read().unwrap().clone()
    }

    fn configure(&self, settings: &Map<String, Value>) {
        self.pictures.set_google_key(settings.get("serpapi_key").and_then(Value::as_str).unwrap_or_default());
        *self.prompts.write().unwrap() = Prompts::read(settings);
    }

    fn print(&self, svg: &str) -> Result<&'static str, String> {
        self.printer.print(self.renderer.render(svg)?)?;
        Ok(self.progress("Печатаю."))
    }

    fn progress(&self, online: &'static str) -> &'static str {
        if self.printer.online() { online } else { "Принтер не на связи. Напечатаю, как только он подключится." }
    }

    /// Answers within `PATIENCE`; a slower search goes on, and only its failure is spoken.
    async fn order(self: &Arc<Self>, host: &process::HostLink, wish: String, character: bool) -> Result<&'static str, String> {
        let studio = self.clone();
        let prompts = self.prompts();
        let mut work = tokio::spawn(async move {
            let raster = studio.pictures.find(&wish, if character { &prompts.character_words } else { &prompts.object_words }, character).await?;
            studio.printer.print(raster)
        });
        if let Ok(done) = tokio::time::timeout(PATIENCE, &mut work).await {
            done.map_err(|_| "поиск сломался".to_string())??;
            return Ok(self.progress("Печатаю."));
        }
        let host = host.clone();
        tokio::spawn(async move {
            match work.await {
                Ok(Ok(())) => return,
                Ok(Err(e)) => log::note(format!("Не вышло: {e}")),
                Err(e) => log::note(format!("Поиск сломался: {e}")),
            }
            let text = "Наклейка не вышла. Причина в логе плагина.";
            let _ = host.call("say", json!({"text": text}), Duration::from_secs(5)).await;
        });
        Ok(self.progress("Ищу картинку. Напечатаю сам, когда найду."))
    }
}

/// Someone held the printer's button and spoke.
async fn hear(studio: &Arc<Studio>, host: &process::HostLink, speech: Speech) -> Result<(), String> {
    let text = speech::recognize(host, &speech::decode(&speech)?, &studio.prompts().hints).await?;
    log::note(format!("Голос с принтера: «{text}»"));
    let wish: String = speech::wish(&text).chars().take(200).collect();
    if wish.is_empty() {
        return Err("не расслышал, что напечатать".into());
    }
    studio.order(host, wish, true).await.map(drop)
}

struct Stickers {
    studio: Arc<Studio>,
    host: process::HostLink,
}

impl Stickers {
    async fn tool(&self, arguments: &Value) -> Result<Value, String> {
        let text = |key: &str| arguments[key].as_str().map(str::trim).filter(|v| !v.is_empty());
        if let Some(svg) = text("svg") {
            return self.studio.print(svg).map(|answer| json!(answer));
        }
        let wish: String = text("request").ok_or("Передай в request, что напечатать.")?.chars().take(200).collect();
        let how = self.studio.prompts().how_to_draw;
        let draw = |reason: &str| format!("{reason} Нарисуй сам и вызови инструмент ещё раз с параметром svg. {how}");
        if arguments["kind"] == "надпись" {
            return Err(draw("Надписи в интернете не ищу."));
        }
        let character = arguments["kind"] != "предмет";
        self.studio.order(&self.host, wish, character).await.map(|answer| json!(answer)).map_err(|e| draw(&format!("Картинка не нашлась: {e}.")))
    }

    async fn action(&self, id: &str) -> Result<Value, String> {
        let studio = &self.studio;
        let message = match id {
            "test" => studio.print(include_str!("../assets/cat.svg"))?.to_string(),
            "find" => match studio.order(&self.host, studio.prompts().sample, true).await {
                Ok(answer) => answer.into(),
                Err(_) => log::recent(),
            },
            "log" => log::recent(),
            "requests" => log::requests(),
            _ => format!(
                "{} {} {}",
                if studio.printer.online() { "Принтер на связи." } else { "Принтер не подключён к колонке." },
                if studio.pictures.has_google_key() { "Ищу в Яндексе, Bing, DuckDuckGo и Google." } else { "Ищу в Яндексе, Bing и DuckDuckGo." },
                if speech::available(&self.host).await { "Плагин «Распознавание речи» на месте, голос с принтера понимаю." } else { "Голос с принтера не понимаю: установите и включите плагин «Распознавание речи»." },
            ),
        };
        Ok(json!({"message": message}))
    }
}

impl Plugin for Stickers {
    fn tools(&self) -> Vec<Value> {
        vec![json!({
            "type": "function", "name": TOOL, "description": self.studio.prompts().about,
            "parameters": {
                "type": "object",
                "properties": {
                    "request": {"type": "string", "description": "Что напечатать, коротко, как запрос в поиск картинок: «спрунки орен», «человек-паук», «кот в шляпе». Имена героев не меняй и не переводи."},
                    "kind": {"type": "string", "enum": ["персонаж", "предмет", "надпись"], "description": "персонаж: герой, зверь или человек. предмет: вещь, машина, еда, растение. надпись: нужен текст, поздравление или открытка."},
                    "svg": {"type": "string", "description": "Готовый рисунок <svg viewBox=\"0 0 384 384\">…</svg>. Только если инструмент попросил нарисовать самому."},
                },
                "required": ["request", "kind"],
            },
        })]
    }

    fn configure(&self, settings: Map<String, Value>) {
        self.studio.configure(&settings);
    }

    fn request(&self, method: &str, params: Value) -> Response<'_> {
        let method = method.to_owned();
        Box::pin(async move {
            match method.as_str() {
                "tool" if params["name"] == TOOL => self.tool(&params["arguments"]).await,
                "tool" => Err("Нет такого инструмента.".into()),
                "panel.action" => self.action(params["action"].as_str().unwrap_or_default()).await,
                _ => Ok(Value::Null),
            }
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let result = process::serve_rpc(|init, host| {
        let listener = std::net::TcpListener::bind(("0.0.0.0", PORT))
            .and_then(|l| l.set_nonblocking(true).map(|()| l))
            .and_then(tokio::net::TcpListener::from_std)
            .map_err(|e| format!("Порт {PORT} занят: {e}"))?;
        let pictures = Pictures::new(pictures::web());
        speech::drop_old_model();
        let (printer, mut speeches) = Printer::start(listener);
        let studio = Arc::new(Studio { renderer: Renderer::new(), pictures, printer, prompts: RwLock::new(Prompts::read(&init.settings)) });
        studio.configure(&init.settings);
        let (listening, speaker) = (studio.clone(), host.clone());
        tokio::spawn(async move {
            while let Some(speech) = speeches.recv().await {
                if let Err(e) = hear(&listening, &speaker, speech).await {
                    log::note(format!("Не вышло: {e}"));
                    let _ = speaker.call("say", json!({"text": format!("Наклейка не вышла: {e}.")}), Duration::from_secs(5)).await;
                }
            }
        });
        Ok(Box::new(Stickers { studio, host }))
    })
    .await;
    // Returning would wait for tokio's stdin thread, which is stuck in a read.
    std::process::exit(result.is_err() as i32);
}
