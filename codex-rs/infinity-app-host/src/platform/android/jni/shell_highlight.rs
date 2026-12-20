//! Android-only presentation adapter for the upstream Bash highlighting query.

use jni::JNIEnv;
use jni::objects::{JObject, JString};
use jni::sys::{jint, jintArray};
use std::sync::OnceLock;
use tree_sitter::{Parser, Query, QueryCursor, StreamingIterator};

// JNI 协议的颜色类别；与 ShellToken 的 wireId 对应。
#[repr(i32)]
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Token {
    Comment = 1,
    Keyword = 2,
    String = 3,
    Variable = 4,
    Literal = 5,
    Title = 6,
}

impl Token {
    fn from_capture(capture: &str) -> Option<Self> {
        match capture {
            "comment" => Some(Self::Comment),
            "keyword" => Some(Self::Keyword),
            "string" => Some(Self::String),
            "property" | "operator" | "embedded" => Some(Self::Variable),
            "constant" | "number" => Some(Self::Literal),
            "function" => Some(Self::Title),
            _ => None,
        }
    }
}

fn append_spans(
    parser: &mut Parser,
    query: &Query,
    text: &str,
    offset: usize,
    spans: &mut Vec<(usize, usize, Token)>,
) -> anyhow::Result<()> {
    let tree = parser
        .parse(text, None)
        .ok_or_else(|| anyhow::anyhow!("Bash 语法树未生成"))?;
    let mut cursor = QueryCursor::new();
    let names = query.capture_names();
    let mut matches = cursor.matches(query, tree.root_node(), text.as_bytes());
    while let Some(entry) = matches.next() {
        for capture in entry.captures {
            let node = capture.node;
            let range = node.byte_range();
            if !range.is_empty()
                && let Some(token) = Token::from_capture(names[capture.index as usize])
            {
                spans.push((offset + range.start, offset + range.end, token));
            }
        }
    }
    Ok(())
}

fn wrapped_script(command: &str) -> Option<(usize, &str)> {
    let (program, rest) = command.split_once(char::is_whitespace)?;
    if !matches!(program.rsplit('/').next(), Some("sh" | "bash" | "zsh")) {
        return None;
    }
    let (flag, rest) = rest.trim_start().split_once(char::is_whitespace)?;
    if !matches!(flag, "-c" | "-lc") {
        return None;
    }
    let quoted = rest.trim_start();
    let script = quoted.strip_prefix('\'')?.strip_suffix('\'')?;
    if script.contains('\'') {
        return None;
    }
    Some((command.len() - quoted.len(), script))
}

fn shell_spans(command: &str) -> anyhow::Result<Vec<jint>> {
    static QUERY: OnceLock<Result<Query, tree_sitter::QueryError>> = OnceLock::new();
    let language = tree_sitter_bash::LANGUAGE.into();
    let query = QUERY
        .get_or_init(|| Query::new(&language, tree_sitter_bash::HIGHLIGHT_QUERY))
        .as_ref()
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let mut parser = Parser::new();
    parser.set_language(&language)?;

    let mut spans = Vec::new();
    if let Some((quote, script)) = wrapped_script(command) {
        // 保留外层引号，内部脚本独立使用同一份 Bash 查询，与 Web 的展示边界一致。
        append_spans(&mut parser, query, &command[..quote], 0, &mut spans)?;
        spans.push((quote, quote + 1, Token::String));
        append_spans(&mut parser, query, script, quote + 1, &mut spans)?;
        spans.push((command.len() - 1, command.len(), Token::String));
    } else {
        append_spans(&mut parser, query, command, 0, &mut spans)?;
    }
    // 先绘制外层，再绘制内层（例如双引号内的变量）。
    spans.sort_unstable_by_key(|&(start, end, token)| (start, std::cmp::Reverse(end), token));
    spans.dedup();
    // Tree-sitter 使用 UTF-8 字节，Compose 使用 UTF-16 偏移；中文和表情不能偏移位置。
    let mut utf16 = vec![0; command.len() + 1];
    let mut position = 0;
    for (byte, character) in command.char_indices() {
        utf16[byte] = position;
        position += character.len_utf16() as jint;
    }
    utf16[command.len()] = position;
    Ok(spans
        .into_iter()
        .flat_map(|(start, end, token)| [utf16[start], utf16[end], token as jint])
        .collect())
}

fn highlight(env: &mut JNIEnv<'_>, source: &JString<'_>) -> anyhow::Result<jintArray> {
    let source: String = env.get_string(source)?.into();
    let ranges = shell_spans(&source)?;
    let array = env.new_int_array(i32::try_from(ranges.len())?)?;
    env.set_int_array_region(&array, 0, &ranges)?;
    Ok(array.into_raw())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_ririv_infinity_floatingchat_NativeShellHighlight_highlight(
    mut env: JNIEnv<'_>,
    _receiver: JObject<'_>,
    source: JString<'_>,
) -> jintArray {
    match highlight(&mut env, &source) {
        Ok(ranges) => ranges,
        Err(_) => {
            // 不把命令、路径或可能的凭据放进异常和日志。
            if matches!(env.exception_check(), Ok(false)) {
                let _ = env.throw_new(
                    "java/lang/IllegalStateException",
                    "Bash highlighting failed",
                );
            }
            std::ptr::null_mut()
        }
    }
}
