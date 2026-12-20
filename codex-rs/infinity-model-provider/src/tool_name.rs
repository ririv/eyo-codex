/// 独立保留 Codex 工具身份，不与提供商的扁平 wire 名称混为一谈。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelProviderToolName {
    Plain(String),
    Namespaced { namespace: String, name: String },
}

impl ModelProviderToolName {
    pub fn from_parts(namespace: Option<String>, name: String) -> Self {
        match namespace {
            Some(namespace) => Self::Namespaced { namespace, name },
            None => Self::Plain(name),
        }
    }

    pub fn wire_name(&self) -> String {
        match self {
            Self::Plain(name) => name.clone(),
            Self::Namespaced { namespace, name } => {
                format!("ns_{}_{}_{}", namespace.len(), namespace, name)
            }
        }
    }

    pub fn into_parts(self) -> (Option<String>, String) {
        match self {
            Self::Plain(name) => (None, name),
            Self::Namespaced { namespace, name } => (Some(namespace), name),
        }
    }
}
