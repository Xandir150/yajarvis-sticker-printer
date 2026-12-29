//! Finds a ready picture on the web: Yandex, Bing, DuckDuckGo, then Google through SerpApi.
//! How to ask the first three was learnt from the engines of SearXNG (AGPL-3.0-or-later).
use crate::{
    drawing::{self, Raster},
    log::note,
};
use jarvis_plugin_sdk::Value;
use std::{
    collections::{HashMap, VecDeque},
    pin::Pin,
    sync::{Mutex, RwLock},
    time::{Duration, Instant},
};

const BATCH: usize = 6;
const BATCHES: usize = 2;
const REMEMBERED: usize = 100;
const SMALLEST: u64 = 150;
const LARGEST: u64 = 3000;
/// The next picture is quicker than a slow site.
const SLOWEST: Duration = Duration::from_secs(4);
const HEAVIEST: usize = 8 * 1024 * 1024;
/// The first three have no picture API, only what their own pages use.
const BROWSER: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36";
/// Watermarks, or a painted chequerboard in place of transparency.
const BAD_SITES: [&str; 14] = [
    "pngwing", "klipartz", "pngtree", "pngegg", "freepik", "shutterstock", "depositphotos", "dreamstime", "alamy", "istock", "vectorstock", "123rf",
    "gettyimages", "lookaside",
];

/// A plain GET: address in, body out. Errors are short and never contain the address: it may hold a key.
pub type Web = Box<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>> + Send + Sync>;

pub fn web() -> Web {
    let http = reqwest::Client::builder()
        .user_agent(BROWSER)
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(8))
        .build()
        .expect("the TLS setup is compiled in");
    Box::new(move |url| {
        let request = http.get(&url).header("accept-language", "ru");
        let request = if url.starts_with("https://duckduckgo.com") { request.header("referer", "https://duckduckgo.com/") } else { request };
        Box::pin(async move {
            let mut reply = request.send().await.map_err(short)?;
            match reply.status().as_u16() {
                200 => {}
                401 => return Err("ключ SerpApi не подходит".into()),
                429 => return Err("лимит поиска исчерпан".into()),
                status => return Err(format!("отказ {status}")),
            }
            let mut body = vec![];
            while let Some(part) = reply.chunk().await.map_err(short)? {
                body.extend_from_slice(&part);
                if body.len() > HEAVIEST {
                    return Err("слишком тяжёлая".into());
                }
            }
            Ok(body)
        })
    })
}

/// A network error in a few words, never with the address: it may hold a key.
pub fn short(e: reqwest::Error) -> String {
    let mut cause: &dyn std::error::Error = &e;
    while let Some(deeper) = cause.source() {
        cause = deeper;
    }
    // The outermost error is the only one with the address in it.
    let cause = if std::error::Error::source(&e).is_some() { cause.to_string() } else { "без подробностей".into() };
    format!("{} ({})", if e.is_timeout() { "нет ответа" } else { "нет соединения" }, cause.chars().take(60).collect::<String>())
}

pub struct Pictures {
    web: Web,
    google_key: RwLock<String>,
    /// Asking again for the same thing prints the next picture and costs no search.
    found: Mutex<HashMap<String, VecDeque<String>>>,
}

impl Pictures {
    pub fn new(web: Web) -> Self {
        Self { web, google_key: RwLock::default(), found: Mutex::default() }
    }

    pub fn set_google_key(&self, key: &str) {
        *self.google_key.write().unwrap() = key.trim().into();
    }

    pub fn has_google_key(&self) -> bool {
        !self.google_key.read().unwrap().is_empty()
    }

    /// Errors are short Russian phrases that can be spoken aloud.
    pub async fn find(&self, wish: &str, extra: &str, character: bool) -> Result<Raster, String> {
        let query = format!("{wish} {extra}");
        // Things are often wide or made of parts; a character is one figure.
        let enough = if character { 0.5 } else { 0.2 };
        note(format!("Запрос «{query}»"));
        let known = self.found.lock().unwrap().get(&query).cloned();
        let mut links = match known {
            Some(links) => links,
            None => self.search(&query, character).await?,
        };
        let mut best: Option<(Raster, f32)> = None;
        for _ in 0..BATCHES {
            // Together, so that a slow site costs nothing when the next one is ready.
            let batch: Vec<_> = links
                .drain(..links.len().min(BATCH))
                .map(|link| {
                    let load = tokio::time::timeout(SLOWEST, (self.web)(link.clone()));
                    (link, tokio::spawn(load))
                })
                .collect();
            let mut batch = batch.into_iter();
            for (link, load) in batch.by_ref() {
                let file = load.await.ok().and_then(Result::ok).unwrap_or_else(|| Err("долго открывается".into()));
                match file.and_then(|file| drawing::picture(&file)) {
                    Ok((raster, single)) => {
                        if best.as_ref().is_none_or(|(_, most)| single > *most) {
                            best = Some((raster, single));
                        }
                        note(format!("{}: открылась, один герой на {:.0}%", site(&link), single * 100.0));
                        if single >= enough {
                            links.push_back(link);
                            break;
                        }
                    }
                    Err(e) => note(format!("{}: {e}", site(&link))),
                }
            }
            for (link, load) in batch.rev() {
                load.abort();
                links.push_front(link);
            }
            if links.is_empty() || best.as_ref().is_some_and(|(_, single)| *single >= enough) {
                break;
            }
        }
        let mut found = self.found.lock().unwrap();
        if found.len() >= REMEMBERED {
            found.clear();
        }
        if links.is_empty() { found.remove(&query) } else { found.insert(query, links) };
        best.map(|(raster, _)| raster).ok_or_else(|| "картинки не открылись".into())
    }

    async fn search(&self, query: &str, character: bool) -> Result<VecDeque<String>, String> {
        let mut problems = vec![];
        for engine in ["Яндекс", "Bing", "DuckDuckGo", "Google"] {
            let started = Instant::now();
            let found = match engine {
                "Яндекс" => self.yandex(query).await,
                "Bing" => self.bing(query).await,
                "DuckDuckGo" => self.duckduckgo(query).await,
                _ if self.has_google_key() => self.google(query).await,
                _ => continue,
            };
            let answer = found.map(|list| (list.len(), choose(&list, character)));
            let problem = match &answer {
                Ok((all, links)) => format!("нашёл {all}, подходит {}", links.len()),
                Err(e) => e.clone(),
            };
            note(format!("{engine}: {problem}, {:.1} с", started.elapsed().as_secs_f32()));
            if let Ok((_, links)) = answer && !links.is_empty() {
                return Ok(links);
            }
            problems.push(format!("{engine}: {problem}"));
        }
        Err(problems.join("; "))
    }

    async fn yandex(&self, query: &str) -> Result<Vec<Found>, String> {
        let page = (self.web)(address("https://yandex.ru/images/search", &[("family", "yes"), ("text", query)])).await?;
        let page = String::from_utf8_lossy(&page);
        let state = page.split("data-state=\"").skip(1).find_map(|text| {
            let state: Value = serde_json::from_str(&unescape(text.split_once('"')?.0)).ok()?;
            state["initialState"]["serpList"].is_object().then_some(state)
        });
        let state = state.ok_or_else(|| no_pictures(&page))?;
        let items = &state["initialState"]["serpList"]["items"];
        let found = items["keys"].as_array().into_iter().flatten().filter_map(|key| {
            let about = &items["entities"][key.as_str()?]["viewerData"];
            let copies = ["dups", "preview"].into_iter().flat_map(|list| about[list].as_array().into_iter().flatten());
            let mut copies: Vec<Found> = copies.map(|copy| Found::new(copy, "url", "w", "h")).collect();
            for copy in &mut copies {
                if copy.url.starts_with("//") {
                    copy.url.insert_str(0, "https:");
                }
            }
            // Yandex's own copy always opens; other sites may refuse or be slow.
            let own = copies.iter().position(|copy| copy.url.contains("//avatars.mds.yandex.net/") && copy.width.min(copy.height) >= SMALLEST);
            (!copies.is_empty()).then(|| copies.swap_remove(own.unwrap_or(0)))
        });
        Ok(found.collect())
    }

    async fn bing(&self, query: &str) -> Result<Vec<Found>, String> {
        let ask = [("async", "1"), ("first", "1"), ("count", "35"), ("adlt", "strict"), ("qft", "+filterui:photo-transparent"), ("q", query)];
        let page = (self.web)(address("https://www.bing.com/images/async", &ask)).await?;
        let page = String::from_utf8_lossy(&page);
        if !page.contains("class=\"iusc\"") {
            return Err(no_pictures(&page));
        }
        let size = |text: &str, key: &str| {
            let digits: String = text.split_once(key)?.1.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        };
        let found = page.split("class=\"iusc\"").skip(1).filter_map(|text| {
            let about = text.split_once(" m=\"")?.1.split_once('"')?.0;
            let about: Value = serde_json::from_str(&unescape(about)).ok()?;
            Some(Found { url: about["murl"].as_str()?.into(), width: size(text, "expw=")?, height: size(text, "exph=")? })
        });
        Ok(found.collect())
    }

    async fn duckduckgo(&self, query: &str) -> Result<Vec<Found>, String> {
        let page = (self.web)(address("https://duckduckgo.com/", &[("iax", "images"), ("ia", "images"), ("kp", "1"), ("q", query)])).await?;
        let page = String::from_utf8_lossy(&page);
        let pass: String = page
            .split_once("vqd=")
            .map(|(_, rest)| rest.trim_start_matches(['"', '\'']).chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect())
            .unwrap_or_default();
        let ask = [("l", "ru-ru"), ("o", "json"), ("p", "1"), ("kp", "1"), ("f", ",,,,,"), ("vqd", &pass), ("q", query)];
        let reply = (self.web)(address("https://duckduckgo.com/i.js", &ask)).await?;
        let list: Value = serde_json::from_slice(&reply).unwrap_or_default();
        let list = list["results"].as_array().ok_or_else(|| no_pictures(&String::from_utf8_lossy(&reply)))?;
        Ok(list.iter().map(|item| Found::new(item, "image", "width", "height")).collect())
    }

    async fn google(&self, query: &str) -> Result<Vec<Found>, String> {
        let key = self.google_key.read().unwrap().clone();
        let ask = [("engine", "google_images"), ("hl", "ru"), ("safe", "active"), ("q", query), ("api_key", &key)];
        let reply: Value = serde_json::from_slice(&(self.web)(address("https://serpapi.com/search.json", &ask)).await?).unwrap_or_default();
        let list = reply["images_results"].as_array().into_iter().flatten();
        Ok(list.filter(|item| item["unsafe"] != true).map(|item| Found::new(item, "original", "original_width", "original_height")).collect())
    }
}

/// Says what came in place of a page of pictures.
fn no_pictures(page: &str) -> String {
    let lower = page.to_lowercase();
    if ["captcha", "challenge"].iter().any(|word| lower.contains(word)) {
        return "просит подтвердить, что я не бот".into();
    }
    let title = page.split_once("<title>").and_then(|(_, rest)| rest.split_once("</title>")).map_or("", |(title, _)| title.trim());
    format!("страница без картинок: «{}», {} КБ", title.chars().take(50).collect::<String>(), page.len() / 1024)
}

fn site(link: &str) -> &str {
    link.split('/').nth(2).unwrap_or(link)
}

fn unescape(attribute: &str) -> String {
    attribute.replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

struct Found {
    url: String,
    width: u64,
    height: u64,
}

impl Found {
    fn new(item: &Value, url: &str, width: &str, height: &str) -> Self {
        let size = |key: &str| item[key].as_u64().unwrap_or(0);
        Self { url: item[url].as_str().unwrap_or_default().into(), width: size(width), height: size(height) }
    }
}

fn address(base: &str, ask: &[(&str, &str)]) -> String {
    reqwest::Url::parse_with_params(base, ask).expect("the base is a constant").into()
}

/// A wide picture of a character is nearly always a crowd.
fn choose(list: &[Found], character: bool) -> VecDeque<String> {
    list.iter()
        .filter(|f| f.url.starts_with("http") && f.width.min(f.height) >= SMALLEST && f.width.max(f.height) <= LARGEST)
        .filter(|f| !(character && f.width * 10 > f.height * 13))
        .filter(|f| !BAD_SITES.iter().any(|site| f.url.contains(site)))
        .map(|f| f.url.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jarvis_plugin_sdk::json;
    use std::sync::Arc;

    /// The web: Yandex and Bing give this page, DuckDuckGo refuses, Google finds, one picture is broken.
    fn internet(page: &'static str) -> (Pictures, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(vec![]));
        let log = asked.clone();
        let png = drawing::tests::png();
        let item = |url: &str, w: u32, h: u32| json!({"original": url, "original_width": w, "original_height": h});
        let google = json!({"images_results": [item("http://crowd", 900, 300), item("https://pngwing.com/a", 500, 500), item("http://broken", 300, 500), item("http://a", 300, 500), item("http://b", 300, 500)]});
        let pictures = Pictures::new(Box::new(move |url| {
            log.lock().unwrap().push(url.clone());
            let answer = match url.as_str() {
                u if u.contains("yandex.ru") || u.contains("bing.com") => page.into(),
                u if u.contains("i.js") => br#"{"challenge": {}}"#.to_vec(),
                u if u.contains("duckduckgo") => b"<script>vqd=\"4-12\";</script>".to_vec(),
                u if u.contains("serpapi") => google.to_string().into_bytes(),
                "http://broken" => b"<html>".to_vec(),
                _ => png.clone(),
            };
            Box::pin(async move { Ok(answer) })
        }));
        (pictures, asked)
    }

    #[tokio::test]
    async fn google_steps_in_and_the_same_wish_gives_the_next_picture() {
        let (pictures, asked) = internet("<html>");
        let refusal = pictures.find("дракон", "png", true).await.unwrap_err();
        assert!(["Яндекс: ", "Bing: ", "DuckDuckGo: "].iter().all(|engine| refusal.contains(engine)));
        pictures.set_google_key(" key\n");
        asked.lock().unwrap().clear();
        for _ in 0..3 {
            pictures.find("кот & пёс", "png", true).await.unwrap();
        }
        let asked = asked.lock().unwrap();
        assert!(asked[3].contains("vqd=4-12&"));
        assert!(asked[4].contains("safe=active") && asked[4].ends_with("&api_key=key") && asked[4].contains("+%26+"));
        assert!(asked[5..].contains(&"http://broken".into()) && asked[5..].iter().all(|url| !url.contains("search")));
        let left = pictures.found.lock().unwrap().values().next().unwrap().clone();
        assert_eq!(left, ["http://b", "http://a"]);
    }

    #[tokio::test]
    async fn bing_answers_without_a_key() {
        let (pictures, asked) = internet(r#"<a class="iusc" m="{&quot;murl&quot;:&quot;http://car?a=1&amp;b=2&quot;,&quot;t&quot;:&quot;it&#39;s&quot;}" href="/x?exph=300&amp;expw=500&amp;"></a>"#);
        pictures.set_google_key("key");
        pictures.find("машина", "png", false).await.unwrap();
        let asked = asked.lock().unwrap();
        assert!(asked[1].contains("adlt=strict"));
        assert_eq!(asked[2..], ["http://car?a=1&b=2"]);
    }

    #[tokio::test]
    async fn yandex_answers_first_with_its_own_copy() {
        let (pictures, asked) = internet(r#"<div data-state="{&quot;a&quot;:1}"></div><div data-state="{&quot;initialState&quot;:{&quot;serpList&quot;:{&quot;items&quot;:{&quot;keys&quot;:[&quot;k&quot;],&quot;entities&quot;:{&quot;k&quot;:{&quot;viewerData&quot;:{&quot;dups&quot;:[{&quot;url&quot;:&quot;http://slow&quot;,&quot;w&quot;:500,&quot;h&quot;:500}],&quot;preview&quot;:[{&quot;url&quot;:&quot;//avatars.mds.yandex.net/i?id=1&amp;n=13&quot;,&quot;w&quot;:300,&quot;h&quot;:300}]}}}}}}}"></div>"#);
        pictures.find("кот", "png", true).await.unwrap();
        let asked = asked.lock().unwrap();
        assert!(asked[0].contains("family=yes"));
        assert_eq!(asked[1..], ["https://avatars.mds.yandex.net/i?id=1&n=13"]);
    }
}
