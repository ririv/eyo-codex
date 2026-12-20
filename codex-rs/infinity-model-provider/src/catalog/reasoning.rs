use super::CatalogError;
use super::ReasoningCapability;
use super::ReasoningOption;
use super::reasoning_profiles::FlatEffortField;
use super::reasoning_profiles::ReasoningProfile;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;

#[derive(Deserialize)]
struct Effort {
    supported_levels: Vec<String>,
    default_level: Option<String>,
}

pub(super) fn read(
    fields: &Value,
    profile: ReasoningProfile,
) -> Result<ReasoningCapability, CatalogError> {
    let invalid = || CatalogError::InvalidResponse("invalid reasoning effort metadata".into());
    let reasoning = &fields["capabilities"]["reasoning"];
    let toggle_off = profile
        .toggle_off_value
        .filter(|_| reasoning["toggle"] == true && reasoning["supported"] != false);
    let toggle_only = |off_effort: &str| ReasoningCapability::Toggle {
        off_effort: off_effort.to_owned(),
    };
    let flat = &fields["effort"];
    let has_flat_effort = match profile.flat_effort_field {
        FlatEffortField::WithSupportedLevels => flat.get("supported_levels").is_some(),
        FlatEffortField::WheneverPresent => !flat.is_null(),
    };
    let effort: Effort = if has_flat_effort {
        Effort::deserialize(flat).map_err(|_| invalid())?
    } else if reasoning["supported"] == false {
        return Ok(ReasoningCapability::Unsupported);
    } else if let Some(levels) = reasoning["effort"].as_array() {
        let default = &reasoning["default"];
        Effort {
            supported_levels: levels
                .iter()
                .map(|level| level.as_str().map(str::to_owned).ok_or_else(invalid))
                .collect::<Result<_, _>>()?,
            default_level: if default["type"] == "effort" {
                Some(default["value"].as_str().ok_or_else(invalid)?.to_owned())
            } else {
                None
            },
        }
    } else {
        return Ok(toggle_off.map_or(ReasoningCapability::Unknown, toggle_only));
    };
    if effort.supported_levels.is_empty()
        && let Some(off_effort) = toggle_off
    {
        return Ok(toggle_only(off_effort));
    }
    declared(effort, profile, toggle_off)
}

fn declared(
    mut effort: Effort,
    profile: ReasoningProfile,
    toggle_off: Option<&str>,
) -> Result<ReasoningCapability, CatalogError> {
    let mut unique = HashSet::new();
    if effort.supported_levels.iter().any(|level| {
        level.trim().is_empty()
            || profile.unlisted_off_value == Some(level.as_str())
            || !unique.insert(level.as_str())
    }) {
        return Err(CatalogError::InvalidResponse(
            "invalid or duplicate reasoning effort level".into(),
        ));
    }
    if effort.default_level.as_ref().is_some_and(|default| {
        !effort.supported_levels.contains(default) && Some(default.as_str()) != toggle_off
    }) {
        return Err(CatalogError::InvalidResponse(
            "default reasoning effort is not supported".into(),
        ));
    }
    if effort.supported_levels.is_empty() {
        return Ok(ReasoningCapability::Unsupported);
    }
    let input_aliases = profile
        .input_aliases
        .iter()
        .filter(|(_, target)| unique.contains(target))
        .map(|&(source, target)| (source.to_owned(), target.to_owned()))
        .collect();
    let off = profile
        .unlisted_off_value
        .or(toggle_off.filter(|off| !unique.contains(off)));
    if let Some(off_value) = off {
        effort.supported_levels.insert(0, off_value.into());
    }
    Ok(ReasoningCapability::Supported {
        options: effort
            .supported_levels
            .into_iter()
            .map(|reasoning_effort| ReasoningOption {
                reasoning_effort,
                description: String::new(),
            })
            .collect(),
        input_aliases,
        default_effort: effort.default_level,
    })
}
