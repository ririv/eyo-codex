use super::CatalogAdapter;

#[derive(Clone, Copy)]
pub(super) enum FlatEffortField {
    WithSupportedLevels,
    WheneverPresent,
}

#[derive(Clone, Copy)]
pub(super) struct ReasoningProfile {
    pub flat_effort_field: FlatEffortField,
    /// 目录不列出、但请求协议允许的关闭值。
    pub unlisted_off_value: Option<&'static str>,
    /// 仅当目录声明开关时使用的、已验证的请求值。
    pub toggle_off_value: Option<&'static str>,
    /// 请求值到目录档位的映射，不作为可选档位展示。
    pub input_aliases: &'static [(&'static str, &'static str)],
}

const DECLARED_LEVELS: ReasoningProfile = ReasoningProfile {
    flat_effort_field: FlatEffortField::WithSupportedLevels,
    unlisted_off_value: None,
    toggle_off_value: None,
    input_aliases: &[],
};

// 官方目录只列开启思考后的档位；关闭值和请求别名见思考模式指南。
// https://api-docs.deepseek.com/zh-cn/api/list-models/
// https://api-docs.deepseek.com/zh-cn/guides/thinking_mode/
const DEEPSEEK: ReasoningProfile = ReasoningProfile {
    flat_effort_field: FlatEffortField::WheneverPresent,
    unlisted_off_value: Some("none"),
    toggle_off_value: None,
    input_aliases: &[
        ("minimal", "low"),
        ("medium", "high"),
        ("xhigh", "high"),
        ("ultra", "max"),
    ],
};

impl CatalogAdapter {
    pub(super) fn reasoning_profile(self, model: &str) -> ReasoningProfile {
        match self {
            Self::OpenaiCompatible => DECLARED_LEVELS,
            Self::Deepseek => DEEPSEEK,
            // Go 会转换 Responses 请求。只为实际验证过 none 能关闭推理的模型映射
            // toggle；仅接受请求不代表关闭生效，不能按提供商整组推断。
            Self::OpencodeGo => ReasoningProfile {
                toggle_off_value: match model {
                    "claude-haiku-5-5" | "minimax-m3" | "qwen3.8-flash" | "qwen3.7-plus" => {
                        Some("none")
                    }
                    _ => None,
                },
                ..DECLARED_LEVELS
            },
        }
    }
}
