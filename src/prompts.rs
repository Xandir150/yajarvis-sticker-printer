//! The texts that steer the assistant and the search. The owner edits them in the panel; the defaults live in plugin.json.
use jarvis_plugin_sdk::{Map, Value};

#[derive(Clone)]
pub struct Prompts {
    /// When to call the tool. The core reads it only when the plugin starts.
    pub about: String,
    pub how_to_draw: String,
    pub character_words: String,
    pub object_words: String,
    pub hints: Vec<String>,
    /// What the panel's «Найти и напечатать» button prints.
    pub sample: String,
}

impl Prompts {
    /// An empty field means the default.
    pub fn read(settings: &Map<String, Value>) -> Self {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).expect("checked by the tests");
        let text = |key: &str| {
            let own = settings.get(key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty());
            let default = || manifest["settings"].as_array()?.iter().find(|field| field["key"] == key)?["default"].as_str();
            own.or_else(default).unwrap_or_default().to_string()
        };
        Self {
            about: text("about"),
            how_to_draw: text("how_to_draw"),
            character_words: text("character_words"),
            object_words: text("object_words"),
            hints: text("hints").split(',').map(str::trim).filter(|word| !word.is_empty()).map(String::from).collect(),
            sample: text("sample"),
        }
    }
}

#[test]
fn own_texts_replace_the_defaults() {
    let default = Prompts::read(&Map::new());
    assert!([&default.about, &default.how_to_draw, &default.character_words, &default.object_words, &default.sample].iter().all(|text| !text.is_empty()));
    assert!(!default.hints.is_empty());
    let own = jarvis_plugin_sdk::json!({"about": " своё ", "how_to_draw": " ", "hints": "робот, ,дракон"});
    let own = Prompts::read(own.as_object().unwrap());
    assert_eq!((own.about.as_str(), own.hints.len()), ("своё", 2));
    assert_eq!(own.how_to_draw, default.how_to_draw);
}
