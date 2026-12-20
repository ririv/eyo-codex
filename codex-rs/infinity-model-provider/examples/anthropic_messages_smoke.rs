use std::env;
use std::io;

use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use futures::StreamExt;
use infinity_model_provider::AnthropicMessagesProvider;
use infinity_model_provider::ModelWireStreamEvent;
use infinity_model_provider::client::AnthropicMessagesClientConfig;
use infinity_model_provider::turn_request_from_codex_items;

const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 128;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = SmokeArgs::parse(env::args().skip(1).collect())?;
    let api_key = read_api_key()?;
    let config = AnthropicMessagesClientConfig::from_api_key(args.base_url, api_key)?;
    let provider = AnthropicMessagesProvider::new(config);
    let input = vec![
        ResponseItem::Message {
            id: None,
            role: "developer".to_string(),
            content: vec![ContentItem::InputText {
                text: args.developer,
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
            encrypted_content: None,
            status: None,
        },
        ResponseItem::Message {
            id: None,
            role: "user".to_string(),
            content: vec![ContentItem::InputText { text: args.prompt }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
            encrypted_content: None,
            status: None,
        },
    ];
    let request = turn_request_from_codex_items(
        args.model,
        args.max_output_tokens,
        &BaseInstructions {
            text: args.system,
            provenance: None,
        },
        &input,
        &[],
    )?;

    let mut stream = provider.stream_turn(request).await?;
    while let Some(event) = stream.next().await {
        match event? {
            ModelWireStreamEvent::MessageStarted { id, model } => {
                println!("message_started id={id} model={model}");
            }
            ModelWireStreamEvent::TextDelta { text, .. } => {
                print!("{text}");
            }
            ModelWireStreamEvent::MessageCompleted { stop_reason, usage } => {
                println!();
                println!("message_completed stop_reason={stop_reason:?} usage={usage:?}");
            }
            ModelWireStreamEvent::Ping => {
                println!("ping");
            }
            ModelWireStreamEvent::ContentBlockStopped { .. } => {}
            event => {
                println!("{event:?}");
            }
        }
    }

    Ok(())
}

#[derive(Debug)]
struct SmokeArgs {
    base_url: String,
    model: String,
    system: String,
    developer: String,
    prompt: String,
    max_output_tokens: u32,
}

impl SmokeArgs {
    fn parse(args: Vec<String>) -> Result<Self, String> {
        let mut base_url = None;
        let mut model = None;
        let mut system = String::new();
        let mut developer = String::new();
        let mut prompt = Some("请用一句中文回复：Anthropic Messages smoke test 正常。".to_string());
        let mut max_output_tokens = DEFAULT_MAX_OUTPUT_TOKENS;
        let mut iter = args.into_iter();

        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--base-url" => {
                    base_url = Some(next_value(&mut iter, "--base-url")?);
                }
                "--model" => {
                    model = Some(next_value(&mut iter, "--model")?);
                }
                "--system" => {
                    system = next_value(&mut iter, "--system")?;
                }
                "--developer" => {
                    developer = next_value(&mut iter, "--developer")?;
                }
                "--prompt" => {
                    prompt = Some(next_value(&mut iter, "--prompt")?);
                }
                "--max-output-tokens" => {
                    let value = next_value(&mut iter, "--max-output-tokens")?;
                    max_output_tokens = value
                        .parse()
                        .map_err(|err| format!("invalid --max-output-tokens: {err}"))?;
                }
                "--help" | "-h" => {
                    return Err(usage());
                }
                other => {
                    return Err(format!("unknown argument `{other}`\n\n{}", usage()));
                }
            }
        }

        Ok(Self {
            base_url: base_url.ok_or_else(usage)?,
            model: model.ok_or_else(usage)?,
            system,
            developer,
            prompt: prompt.expect("prompt 有默认值"),
            max_output_tokens,
        })
    }
}

fn next_value(iter: &mut impl Iterator<Item = String>, name: &str) -> Result<String, String> {
    iter.next()
        .ok_or_else(|| format!("missing value for {name}\n\n{}", usage()))
}

fn read_api_key() -> Result<String, String> {
    if let Ok(value) = env::var("ANTHROPIC_API_KEY") {
        return Ok(value);
    }

    eprintln!("ANTHROPIC_API_KEY is not set. Paste API key and press Enter:");
    let mut value = String::new();
    io::stdin()
        .read_line(&mut value)
        .map_err(|err| format!("failed to read API key: {err}"))?;
    let value = value.trim().to_string();
    if value.is_empty() {
        return Err("API key is empty".to_string());
    }
    Ok(value)
}

fn usage() -> String {
    "usage: anthropic_messages_smoke --base-url <url> --model <model> [--system <text>] [--developer <text>] [--prompt <text>] [--max-output-tokens <n>]".to_string()
}
