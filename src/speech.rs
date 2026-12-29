//! The voice from the printer's microphone to words: the plugin «Распознавание речи» does it, asked through the core.
use base64::{Engine, engine::general_purpose::STANDARD};
use jarvis_plugin_sdk::{Value, json, process::HostLink};
use opus_decoder::OpusDecoder;

const RATE: u32 = 16_000;
const RECOGNIZER: &str = "local-speech";

pub async fn recognize(host: &HostLink, sound: &[i16], hints: &[String]) -> Result<String, String> {
    let bytes: Vec<u8> = sound.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    let request = json!({"audio_b64": STANDARD.encode(bytes), "format": "pcm", "rate": RATE, "language": "ru", "hints": hints});
    text(&host.call_plugin(RECOGNIZER, "transcribe_audio", request, 60_000).await?)
}

fn text(reply: &Value) -> Result<String, String> {
    if reply["ok"] == true {
        return Ok(reply["result"]["text"].as_str().unwrap_or_default().into());
    }
    Err(match reply["code"].as_str() {
        Some("not_found") => "установите и включите плагин «Распознавание речи»".into(),
        _ => reply["error"].as_str().unwrap_or("речь не распознана").trim_end_matches('.').into(),
    })
}

pub async fn available(host: &HostLink) -> bool {
    host.plugins().await.is_ok_and(|list| list.as_array().is_some_and(|list| list.iter().any(|plugin| plugin["id"] == RECOGNIZER)))
}

/// Versions 1.7 kept their own copy of the model here, 40 MB.
pub fn drop_old_model() {
    for name in ["en-ru-uk.tzf", "silero_vad.onnx"] {
        let _ = std::fs::remove_file(name);
    }
}

pub fn decode(packets: &[Vec<u8>]) -> Result<Vec<i16>, String> {
    let mut decoder = OpusDecoder::new(RATE, 1).map_err(|e| e.to_string())?;
    let mut frame = vec![0i16; decoder.max_frame_size_per_channel()];
    let mut sound = vec![];
    for packet in packets {
        // One spoiled packet is not a lost phrase.
        if let Ok(samples) = decoder.decode(packet, &mut frame, false) {
            sound.extend_from_slice(&frame[..samples]);
        }
    }
    if sound.is_empty() { Err("непонятный формат звука".into()) } else { Ok(sound) }
}

/// «напечатай мне дракона пожалуйста» is a search for «дракона».
pub fn wish(text: &str) -> String {
    const EXTRA: [&str; 22] = [
        "джарвис", "алиса", "напечатай", "напечатайте", "напечатать", "распечатай", "распечатать", "печатай", "нарисуй", "сделай", "найди", "хочу",
        "мне", "ну", "а", "пожалуйста", "картинку", "картинка", "наклейку", "наклейка", "стикер", "с",
    ];
    let text = text.to_lowercase().replace([',', '.', '!', '?'], " ");
    let words: Vec<&str> = text.split_whitespace().skip_while(|word| EXTRA.contains(word)).filter(|word| *word != "пожалуйста").collect();
    words.join(" ")
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A tone, in the packets the printer sends.
    pub fn voice() -> Vec<Vec<u8>> {
        include_bytes!("../assets/voice.bin").chunks(160).map(<[u8]>::to_vec).collect()
    }

    #[test]
    fn decodes_the_printers_packets() {
        let mut packets = voice();
        packets.push(vec![0x4b]); // spoiled
        let sound = decode(&packets).unwrap();
        assert_eq!(sound.len(), voice().len() * 320);
        assert!(sound.iter().any(|sample| sample.abs() > 3000));
        assert!(decode(&[]).is_err());
    }

    #[test]
    fn keeps_only_the_subject() {
        assert_eq!(wish("Джарвис, напечатай мне дракона, пожалуйста"), "дракона");
        assert_eq!(wish("кот с шариком"), "кот с шариком");
        assert_eq!(wish("напечатай"), "");
    }

    #[test]
    fn tells_what_the_recognizer_answered() {
        assert_eq!(text(&json!({"ok": true, "result": {"text": "Напечатай кота."}})).unwrap(), "Напечатай кота.");
        assert!(text(&json!({"ok": false, "code": "not_found", "error": "x"})).unwrap_err().contains("установите"));
        assert_eq!(text(&json!({"ok": false, "code": "error", "error": "Модель скачивается."})).unwrap_err(), "Модель скачивается");
    }
}
