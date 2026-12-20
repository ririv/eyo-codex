//! 客户端工具的脚本返回值。直调和时间线仍使用原始内容项。

use codex_protocol::dynamic_tools::DynamicToolCallOutputContentItem as Item;
use serde_json::{Map, Value};

fn text_value(text: String) -> Value {
    // 命令行输出、编号等即使形似 JSON 标量也保留原文。
    if text.trim_start().starts_with(['{', '['])
        && let Ok(value) = serde_json::from_str(&text)
    {
        return value;
    }
    Value::String(text)
}

fn field(key: &str, value: Value) -> Value {
    Value::Object(Map::from_iter([(key.to_owned(), value)]))
}

fn part(item: Item) -> Value {
    match item {
        Item::InputText { text } => field("text", text_value(text)),
        Item::InputImage { image_url } => field("image", Value::String(image_url)),
        Item::InputAudio { audio_url } => field("audio", Value::String(audio_url)),
    }
}

fn with_media(text: String, key: &str, url: String) -> Value {
    let media = Value::String(url);
    match text_value(text) {
        Value::Object(mut fields) if !fields.contains_key(key) => {
            fields.insert(key.to_owned(), media);
            Value::Object(fields)
        }
        // 元数据与媒体同名时不覆盖，保留两个内容项。
        value => Value::Array(vec![field("text", value), field(key, media)]),
    }
}

pub(super) fn result(items: Vec<Item>) -> Value {
    let mut items = items.into_iter();
    match (items.next(), items.next()) {
        (None, _) => Value::Array(Vec::new()),
        (Some(Item::InputText { text }), None) => text_value(text),
        (Some(media), None) => part(media),
        (Some(Item::InputText { text }), Some(Item::InputImage { image_url }))
            if items.len() == 0 =>
        {
            with_media(text, "image", image_url)
        }
        (Some(Item::InputText { text }), Some(Item::InputAudio { audio_url }))
            if items.len() == 0 =>
        {
            with_media(text, "audio", audio_url)
        }
        (Some(first), Some(second)) => {
            Value::Array([first, second].into_iter().chain(items).map(part).collect())
        }
    }
}
