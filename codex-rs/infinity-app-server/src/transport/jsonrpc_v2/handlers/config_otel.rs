//! Project managed telemetry requirements into the v2 protocol without exposing credentials.

use codex_app_server_protocol as v2;
use codex_config::OtelRequirementsToml;
use codex_config::types::OtelExporterKind;
use codex_config::types::OtelHttpProtocol;
use codex_config::types::OtelTlsConfig;

pub(super) fn map_otel_requirements_to_api(otel: OtelRequirementsToml) -> v2::OtelRequirements {
    v2::OtelRequirements {
        tool_result: otel.tool_result.map(|value| v2::OtelToolResultLogConfig {
            max_bytes: value.max_bytes,
        }),
        log_sse_deltas: otel.log_sse_deltas,
        log_user_prompt: otel.log_user_prompt,
        log_agent_responses: otel.log_agent_responses,
        log_guardian_assessments: otel.log_guardian_assessments,
        environment: otel.environment,
        exporter: otel.exporter.map(map_exporter),
        trace_exporter: otel.trace_exporter.map(map_exporter),
        metrics_exporter: otel.metrics_exporter.map(map_exporter),
        span_attributes: otel.span_attributes,
        tracestate: otel.tracestate,
    }
}

fn map_exporter(exporter: OtelExporterKind) -> v2::OtelExporter {
    match exporter {
        OtelExporterKind::None => v2::OtelExporter::None,
        OtelExporterKind::Statsig => v2::OtelExporter::Statsig,
        OtelExporterKind::OtlpHttp {
            endpoint,
            headers,
            protocol,
            tls,
        } => v2::OtelExporter::OtlpHttp {
            endpoint,
            headers: headers
                .into_iter()
                .map(|(name, value)| (name, value.into()))
                .collect(),
            protocol: match protocol {
                OtelHttpProtocol::Binary => v2::OtelHttpProtocol::Binary,
                OtelHttpProtocol::Json => v2::OtelHttpProtocol::Json,
            },
            tls: tls.map(map_tls),
        },
        OtelExporterKind::OtlpGrpc {
            endpoint,
            headers,
            tls,
        } => v2::OtelExporter::OtlpGrpc {
            endpoint,
            headers: headers
                .into_iter()
                .map(|(name, value)| (name, value.into()))
                .collect(),
            tls: tls.map(map_tls),
        },
    }
}

fn map_tls(tls: OtelTlsConfig) -> v2::OtelTlsConfig {
    v2::OtelTlsConfig {
        ca_certificate: tls.ca_certificate.map(Into::into),
        client_certificate: tls.client_certificate.map(Into::into),
        client_private_key: tls.client_private_key.map(Into::into),
    }
}
