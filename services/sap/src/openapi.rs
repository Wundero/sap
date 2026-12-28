use axum::Json;
use axum::extract::State;
use serde_json::{Value, json};

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller};

#[derive(Clone, Copy)]
enum BodySpec<'a> {
    Json(&'a str),
    Binary(&'a str),
}

#[derive(Clone, Copy)]
struct OperationSpec<'a> {
    path: &'a str,
    method: &'a str,
    id: &'a str,
    summary: &'a str,
    tag: &'a str,
    request: Option<BodySpec<'a>>,
    response: Option<BodySpec<'a>>,
    success_status: u16,
    idempotent: bool,
    websocket: bool,
    query: &'a [(&'a str, &'a str)],
}

impl<'a> OperationSpec<'a> {
    fn new(path: &'a str, method: &'a str, id: &'a str, summary: &'a str, tag: &'a str) -> Self {
        Self {
            path,
            method,
            id,
            summary,
            tag,
            request: None,
            response: None,
            success_status: 200,
            idempotent: false,
            websocket: false,
            query: &[],
        }
    }

    fn query(mut self, query: &'a [(&'a str, &'a str)]) -> Self {
        self.query = query;
        self
    }

    fn json_request(mut self, schema: &'a str) -> Self {
        self.request = Some(BodySpec::Json(schema));
        self
    }

    fn binary_request(mut self, media_type: &'a str) -> Self {
        self.request = Some(BodySpec::Binary(media_type));
        self
    }

    fn json_response(mut self, schema: &'a str) -> Self {
        self.response = Some(BodySpec::Json(schema));
        self
    }

    fn binary_response(mut self, media_type: &'a str) -> Self {
        self.response = Some(BodySpec::Binary(media_type));
        self
    }

    fn status(mut self, status: u16) -> Self {
        self.success_status = status;
        self
    }

    fn idempotent(mut self) -> Self {
        self.idempotent = true;
        self
    }

    fn websocket(mut self) -> Self {
        self.websocket = true;
        self
    }
}

fn operation(paths: &mut Value, spec: &OperationSpec<'_>) {
    let mut responses = json!({
        "400": {"description": "Invalid request"},
        "401": {"description": "Authentication failed"},
        "403": {"description": "Permission denied"}
    });
    if spec.websocket {
        responses["101"] = json!({"description": "WebSocket upgrade"});
    } else {
        let status = spec.success_status.to_string();
        let description = if spec.success_status == 204 {
            "No content"
        } else {
            "Successful response"
        };
        responses[status] = match spec.response {
            Some(BodySpec::Json(schema)) => json!({
                "description": description,
                "content": {
                    "application/json": {
                        "schema": {"$ref": format!("#/components/schemas/{schema}")}
                    }
                }
            }),
            Some(BodySpec::Binary(media_type)) => json!({
                "description": description,
                "content": {
                    media_type: {"schema": {"type": "string", "format": "binary"}}
                }
            }),
            None => json!({"description": description}),
        };
    }
    let mut op = json!({
        "operationId": spec.id,
        "summary": spec.summary,
        "tags": [spec.tag],
        "responses": responses
    });
    if spec.websocket {
        op["x-websocket"] = json!(true);
    }
    match spec.request {
        Some(BodySpec::Json(schema)) => {
            op["requestBody"] = json!({
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {"$ref": format!("#/components/schemas/{schema}")}
                    }
                }
            });
        }
        Some(BodySpec::Binary(media_type)) => {
            op["requestBody"] = json!({
                "required": true,
                "content": {
                    media_type: {"schema": {"type": "string", "format": "binary"}}
                }
            });
        }
        None => {}
    }
    let mut parameters = Vec::new();
    let mut rest = spec.path;
    while let Some(start) = rest.find('{') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('}') else { break };
        parameters.push(json!({
            "name": &rest[..end],
            "in": "path",
            "required": true,
            "schema": {"type": "string", "format": "uuid"}
        }));
        rest = &rest[end + 1..];
    }
    for (name, kind) in spec.query {
        let schema = match *kind {
            "uuid" => json!({"type": "string", "format": "uuid"}),
            "boolean" => json!({"type": "boolean"}),
            "integer" => json!({"type": "integer"}),
            _ => json!({"type": "string"}),
        };
        parameters.push(json!({
            "name": name,
            "in": "query",
            "required": false,
            "schema": schema
        }));
    }
    if spec.idempotent {
        parameters.push(json!({
            "name": "Idempotency-Key",
            "in": "header",
            "required": false,
            "schema": {"type": "string", "maxLength": 255}
        }));
    }
    if !parameters.is_empty() {
        op["parameters"] = Value::Array(parameters);
    }
    paths[spec.path][spec.method] = op;
}

fn document(operations: &[OperationSpec<'_>]) -> Value {
    let mut paths = json!({});
    for operation_spec in operations {
        operation(&mut paths, operation_spec);
    }
    json!({
        "openapi": "3.1.0",
        "info": {"title": "SAP API", "version": "1.0.0"},
        "servers": [{"url": "/"}],
        "security": [{"bearerAuth": []}],
        "paths": paths,
        "components": {
            "securitySchemes": {
                "bearerAuth": {"type": "http", "scheme": "bearer"}
            },
            "schemas": schemas()
        }
    })
}

fn schemas() -> Value {
    let mut schemas = json!({
                        "CompliancePolicyInput": {
                            "oneOf": [
                                {"type": "string", "enum": ["local", "private", "baa", "open"]},
                                {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "properties": {
                                        "level": {"type": "string", "enum": ["local", "private", "baa", "open"]},
                                        "zero_retention": {"type": "boolean"},
                                        "allow_foreign_residency": {"type": "boolean"},
                                        "reason": {"type": "string"}
                                    }
                                }
                            ]
                        },
                        "PolicyInput": {
                            "type": "object",
                            "additionalProperties": true,
                            "properties": {
                                "compliance": {"$ref": "#/components/schemas/CompliancePolicyInput"}
                            }
                        },
                        "CompliancePolicy": {
                            "type": "object",
                            "required": ["level", "zero_retention", "allow_foreign_residency", "overridden"],
                            "properties": {
                                "level": {"type": "string", "enum": ["local", "private", "baa", "open"]},
                                "zero_retention": {"type": "boolean"},
                                "allow_foreign_residency": {"type": "boolean"},
                                "overridden": {"type": "boolean"},
                                "reason": {"type": "string"}
                            }
                        },
                        "Policy": {
                            "type": "object",
                            "additionalProperties": true,
                            "properties": {
                                "compliance": {"$ref": "#/components/schemas/CompliancePolicy"}
                            }
                        },
                        "NamedSpeakerSource": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["name"],
                            "properties": {
                                "name": {"type": "string", "minLength": 1, "maxLength": 128},
                                "user_ids": {
                                    "type": "array",
                                    "maxItems": 100,
                                    "items": {"type": "string"}
                                }
                            }
                        },
                        "ModelAuditRecord": {
                            "type": "object",
                            "required": ["seq", "id", "event_id", "session_id", "job_id", "model_id", "model_version", "checksum", "purpose", "compliance", "subject_hash", "parameters", "prev_hash", "record_hash", "created_at"],
                            "properties": {
                                "seq": {"type": "integer"},
                                "id": {"type": "string", "format": "uuid"},
                                "event_id": {"type": "string", "format": "uuid"},
                                "session_id": {"type": ["string", "null"], "format": "uuid"},
                                "job_id": {"type": ["string", "null"], "format": "uuid"},
                                "model_id": {"type": "string"},
                                "model_version": {"type": "string"},
                                "checksum": {"type": "string"},
                                "purpose": {"type": "string"},
                                "compliance": {
                                    "type": "object",
                                    "required": ["level", "zero_retention", "allow_foreign_residency", "overridden", "override_reason_hash"],
                                    "properties": {
                                        "level": {"type": "string", "enum": ["local", "private", "baa", "open"]},
                                        "zero_retention": {"type": "boolean"},
                                        "allow_foreign_residency": {"type": "boolean"},
                                        "overridden": {"type": "boolean"},
                                        "override_reason_hash": {"type": ["string", "null"]}
                                    }
                                },
                                "subject_hash": {"type": ["string", "null"]},
                                "parameters": {"type": "object", "additionalProperties": true},
                                "prev_hash": {"type": "string"},
                                "record_hash": {"type": "string"},
                                "created_at": {"type": "string", "format": "date-time"}
                            }
                        },
                        "ModelAuditRecordList": {
                            "type": "object",
                            "required": ["records"],
                            "properties": {
                                "records": {
                                    "type": "array",
                                    "items": {"$ref": "#/components/schemas/ModelAuditRecord"}
                                }
                            }
                        },
                        "CreateJob": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["audio_id"],
                            "properties": {
                                "audio_id": {"type": "string", "format": "uuid"},
                                "policy": {"$ref": "#/components/schemas/TranscribePolicy"},
                                "queue": {"type": "string"},
                                "priority": {"type": "integer"}
                            }
                        },
                        "CreatedJob": {
                            "type": "object",
                            "required": ["id", "queue", "priority"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "queue": {"type": "string"},
                                "priority": {"type": "integer"}
                            }
                        },
                        "Job": {
                            "type": "object",
                            "required": ["id", "audio_id", "status", "result", "error"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "audio_id": {"type": "string", "format": "uuid"},
                                "status": {"type": "string", "enum": ["queued", "running", "succeeded", "failed"]},
                                "result": {},
                                "error": {"type": ["string", "null"]}
                            }
                        },
                        "CreateWebhookEndpoint": {
                            "type": "object",
                            "required": ["url", "event_types"],
                            "additionalProperties": false,
                            "properties": {
                                "url": {"type": "string", "format": "uri"},
                                "event_types": {
                                    "type": "array",
                                    "minItems": 1,
                                    "items": {"$ref": "#/components/schemas/WebhookEventType"}
                                }
                            }
                        },
                        "CreatedWebhookEndpoint": {
                            "type": "object",
                            "required": ["id", "url", "event_types", "status", "secret"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "url": {"type": "string", "format": "uri"},
                                "event_types": {
                                    "type": "array",
                                    "items": {"$ref": "#/components/schemas/WebhookEventType"}
                                },
                                "status": {"type": "string", "enum": ["pending", "active", "disabled"]},
                                "secret": {"type": "string"}
                            }
                        },
                        "CreateSession": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "destination": {"type": "string"},
                                "draft_mode": {"type": "string", "enum": ["server", "client"]},
                                "media_type": {"type": "string"},
                                "policy": {"$ref": "#/components/schemas/TranscribePolicy"},
                                "rolling_correction": {
                                    "anyOf": [
                                        {"$ref": "#/components/schemas/RollingCorrectionConfig"},
                                        {"type": "null"}
                                    ]
                                }
                            }
                        },
                        "RollingCorrectionConfig": {
                            "type": "object",
                            "required": ["enabled"],
                            "additionalProperties": false,
                            "properties": {
                                "enabled": {"type": "boolean"},
                                "mode": {"type": "string", "enum": ["window_lifetime", "turn_count"]},
                                "window_lifetime_seconds": {"type": ["integer", "null"], "minimum": 15, "maximum": 900, "default": 30},
                                "turn_count": {"type": ["integer", "null"], "minimum": 5, "maximum": 50}
                            }
                        },
                        "CreatedSession": {
                            "type": "object",
                            "required": ["id", "recording_id", "stream_url", "session_stream_url"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "recording_id": {"type": "string", "format": "uuid"},
                                "stream_url": {"type": "string"},
                                "session_stream_url": {"type": "string"}
                            }
                        },
                        "Session": {
                            "type": "object",
                            "required": ["id", "destination", "draft_mode", "status", "final_job_id", "policy"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "destination": {"type": "string"},
                                "draft_mode": {"type": "string"},
                                "status": {"type": "string", "enum": ["open", "closed"]},
                                "final_job_id": {"type": ["string", "null"], "format": "uuid"},
                                "policy": {"$ref": "#/components/schemas/Policy"}
                            }
                        },
                        "CreateSpeaker": {
                            "type": "object",
                            "required": ["external_id"],
                            "additionalProperties": false,
                            "properties": {
                                "external_id": {"type": "string", "minLength": 1},
                                "display_name": {"type": ["string", "null"]},
                                "candidate_names": {
                                    "type": ["array", "null"],
                                    "items": {"type": "string"},
                                    "default": []
                                },
                                "grant": {
                                    "anyOf": [
                                        {"$ref": "#/components/schemas/NewGrant"},
                                        {"type": "null"}
                                    ]
                                }
                            }
                        },
                        "CreatedSpeaker": {
                            "type": "object",
                            "required": ["id", "external_id", "candidate_names"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "external_id": {"type": "string"},
                                "candidate_names": {
                                    "type": "array",
                                    "items": {"type": "string"}
                                },
                                "grant": {"$ref": "#/components/schemas/CreatedGrant"}
                            }
                        },
                        "Speaker": {
                            "type": "object",
                            "required": ["id", "external_id", "display_name", "candidate_names", "samples"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "external_id": {"type": "string"},
                                "display_name": {"type": ["string", "null"]},
                                "candidate_names": {
                                    "type": "array",
                                    "items": {"type": "string"}
                                },
                                "samples": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "required": ["id", "audio_id", "media_type", "size_bytes"],
                                        "properties": {
                                            "id": {"type": "string", "format": "uuid"},
                                            "audio_id": {"type": "string", "format": "uuid"},
                                            "media_type": {"type": "string"},
                                            "size_bytes": {"type": "integer"}
                                        }
                                    }
                                }
                            }
                        },
                        "CreateConversation": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "destination": {"type": "string"},
                                "media_type": {"type": "string"},
                                "policy": {"$ref": "#/components/schemas/TranscribePolicy"},
                                "voice": {"type": "string"},
                                "language": {"type": "string"},
                                "wake_phrases": {"type": "array", "items": {"type": "string"}},
                                "end_of_thought_silence_ms": {"type": "integer"},
                                "wake_phrase_tolerance": {"type": "number"},
                                "wake_backend": {"type": "string"},
                                "grant": {
                                    "anyOf": [
                                        {"$ref": "#/components/schemas/NewGrant"},
                                        {"type": "null"}
                                    ]
                                }
                            }
                        },
                        "CreatedConversation": {
                            "type": "object",
                            "required": ["id", "session_id", "stream_url", "session_stream_url", "stop_url"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "session_id": {"type": "string", "format": "uuid"},
                                "stream_url": {"type": "string"},
                                "session_stream_url": {"type": "string"},
                                "stop_url": {"type": "string"},
                                "grant": {"$ref": "#/components/schemas/CreatedGrant"}
                            }
                        }
    });
    let extra = [
        json!({
                            "WebhookEventType": {
                                "type": "string",
                                "enum": [
                                    "job.created",
                                    "job.started",
                                    "job.succeeded",
                                    "job.failed",
                                    "session.closed",
                                    "transcript.ready"
                                ]
                            },
                            "WebhookEventEnvelope": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["id", "type", "createdAt", "data"],
                                "properties": {
                                    "id": {"type": "string", "minLength": 1},
                                    "type": {"type": "string", "minLength": 1},
                                    "createdAt": {"type": "string", "minLength": 1},
                                    "data": {}
                                }
                            },
                            "WebhookEndpointVerificationData": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["challenge"],
                                "properties": {
                                    "challenge": {"type": "string", "minLength": 1}
                                }
                            },
                            "JobCreatedEventData": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["job_id", "audio_id"],
                                "properties": {
                                    "job_id": {"type": "string", "minLength": 1},
                                    "audio_id": {"type": ["string", "null"], "minLength": 1}
                                }
                            },
                            "JobEventData": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["job_id"],
                                "properties": {
                                    "job_id": {"type": "string", "minLength": 1}
                                }
                            },
                            "SessionClosedEventData": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["session_id"],
                                "properties": {
                                    "session_id": {"type": "string", "minLength": 1}
                                }
                            },
                            "TranscriptReadyEventData": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["transcript_id", "job_id"],
                                "properties": {
                                    "transcript_id": {"type": "string", "minLength": 1},
                                    "job_id": {"type": "string", "minLength": 1}
                                }
                            },
                            "WebhookEndpoint": {
                                "type": "object",
                                "required": ["id", "url", "event_types", "status"],
                                "properties": {
                                    "id": {"type": "string", "format": "uuid"},
                                    "url": {"type": "string", "format": "uri"},
                                    "event_types": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/WebhookEventType"}
                                    },
                                    "status": {"type": "string", "enum": ["pending", "active", "disabled"]}
                                }
                            },
                            "WebhookDelivery": {
                                "type": "object",
                                "required": ["id", "event_id", "event_type", "endpoint_id", "status", "attempts"],
                                "properties": {
                                    "id": {"type": "string", "format": "uuid"},
                                    "event_id": {"type": "string", "format": "uuid"},
                                    "event_type": {"$ref": "#/components/schemas/WebhookEventType"},
                                    "endpoint_id": {"type": "string", "format": "uuid"},
                                    "status": {"type": "string", "enum": ["pending", "succeeded", "failed"]},
                                    "attempts": {"type": "integer"},
                                    "last_status": {"type": ["integer", "null"]},
                                    "last_error": {"type": ["string", "null"]}
                                }
                            },
                            "WebhookEndpointList": {
                                "type": "array",
                                "items": {"$ref": "#/components/schemas/WebhookEndpoint"}
                            },
                            "WebhookDeliveryList": {
                                "type": "array",
                                "items": {"$ref": "#/components/schemas/WebhookDelivery"}
                            },
                            "TranscriptSpeaker": {
                                "type": "object",
                                "required": ["id", "external_id", "name"],
                                "properties": {
                                    "id": {"type": "string"},
                                    "external_id": {"type": ["string", "null"]},
                                    "name": {"type": ["string", "null"]}
                                }
                            },
                            "TranscriptWord": {
                                "type": "object",
                                "required": ["start_ms", "end_ms", "text", "confidence", "estimated"],
                                "properties": {
                                    "id": {"type": ["string", "null"], "format": "uuid"},
                                    "start_ms": {"type": "integer"},
                                    "end_ms": {"type": "integer"},
                                    "text": {"type": "string"},
                                    "confidence": {"type": ["number", "null"]},
                                    "estimated": {"type": "boolean"}
                                }
                            },
                            "TranscriptContestedSpan": {
                                "type": "object",
                                "required": ["start_word", "end_word", "start_ms", "end_ms", "text", "margin"],
                                "properties": {
                                    "start_word": {"type": "integer"},
                                    "end_word": {"type": "integer"},
                                    "start_ms": {"type": "integer"},
                                    "end_ms": {"type": "integer"},
                                    "text": {"type": "string"},
                                    "margin": {"type": "number"}
                                }
                            },
                            "TranscriptUtterance": {
                                "type": "object",
                                "required": [
                                    "id",
                                    "start_ms",
                                    "end_ms",
                                    "text",
                                    "speaker",
                                    "words",
                                    "agreement_score",
                                    "flagged_for_review",
                                    "contested_spans"
                                ],
                                "properties": {
                                    "id": {"type": "string", "format": "uuid"},
                                    "start_ms": {"type": "integer"},
                                    "end_ms": {"type": "integer"},
                                    "text": {"type": "string"},
                                    "speaker": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/TranscriptSpeaker"},
                                            {"type": "null"}
                                        ]
                                    },
                                    "words": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/TranscriptWord"}
                                    },
                                    "agreement_score": {"type": ["number", "null"]},
                                    "flagged_for_review": {"type": "boolean"},
                                    "contested_spans": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/TranscriptContestedSpan"}
                                    },
                                    "keyterms": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/KeytermMatch"}
                                    }
                                }
                            },
                            "KeytermEntry": {
                                "oneOf": [
                                    {"type": "string", "maxLength": 128},
                                    {
                                        "type": "object",
                                        "additionalProperties": false,
                                        "required": ["keys"],
                                        "properties": {
                                            "keys": {
                                                "type": "array",
                                                "minItems": 1,
                                                "maxItems": 128,
                                                "items": {"type": "string", "maxLength": 128}
                                            }
                                        }
                                    }
                                ]
                            },
                            "FindReplaceEntry": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["key", "value"],
                                "properties": {
                                    "key": {"type": "string"},
                                    "value": {"type": "string"},
                                    "replace": {"type": "boolean", "default": false},
                                    "keys": {
                                        "type": ["array", "null"],
                                        "items": {"type": "string"}
                                    }
                                }
                            },
                            "KeytermMatch": {
                                "type": "object",
                                "required": ["key", "value", "start_index", "end_index", "confidence", "replaced"],
                                "properties": {
                                    "key": {"type": "string"},
                                    "value": {"type": "string"},
                                    "start_index": {"type": "integer"},
                                    "end_index": {"type": "integer"},
                                    "confidence": {"type": "number"},
                                    "replaced": {"type": "boolean"}
                                }
                            },
                            "ChannelSpeakers": {
                                "type": "object",
                                "additionalProperties": true,
                                "description": "Per-channel speaker settings overriding top-level policy fields for that channel; absent fields fall back to request settings.",
                                "properties": {
                                    "min_speakers": {"type": ["integer", "null"], "minimum": 0},
                                    "max_speakers": {"type": ["integer", "null"], "minimum": 0},
                                    "speaker_ids": {
                                        "type": ["array", "null"],
                                        "items": {"type": "string"}
                                    },
                                    "speaker_match_threshold": {"type": ["number", "null"], "minimum": 0, "maximum": 1},
                                    "speaker_labels": {
                                        "type": ["object", "null"],
                                        "additionalProperties": {"type": "string"}
                                    },
                                    "replace_labels_in_transcript": {"type": ["boolean", "null"]}
                                }
                            },
                            "TranscribePolicy": {
                                "type": "object",
                                "additionalProperties": true,
                                "description": "Processing policy. Keyterms are limited to 128 entries, 128 characters per spelling, and 2048 characters total; prompt is limited to 512 characters. Find/replace rules run on final transcript text and support alternate spellings. Modes bundle a prompt, keyterms, and find/replace rules; a request prompt replaces the mode prompt, keyterms are merged, and same-key find/replace rules override the mode entry. Speaker labels override matched speakers' display names, and per-channel speaker settings fall back to top-level speaker settings. Filler-word filtering removes standalone disfluencies from final text after find/replace and is off by default; unlisted languages are unchanged. A qa_flag_threshold in 0..=1 overrides the consensus review threshold for this request.",
                                "properties": {
                                    "language": {"type": ["string", "null"]},
                                    "min_speakers": {"type": ["integer", "null"], "minimum": 0},
                                    "max_speakers": {"type": ["integer", "null"], "minimum": 0},
                                    "stream_id": {"type": ["integer", "null"], "minimum": 0, "maximum": 65535},
                                    "channel_index": {"type": ["integer", "null"], "minimum": 0, "maximum": 65535},
                                    "speaker_ids": {"type": "array", "items": {"type": "string"}},
                                    "speaker_match_threshold": {"type": ["number", "null"], "minimum": 0, "maximum": 1},
                                    "speaker_labels": {
                                        "type": ["object", "null"],
                                        "additionalProperties": {"type": "string"}
                                    },
                                    "replace_labels_in_transcript": {"type": "boolean", "default": true},
                                    "channel_speakers": {
                                        "type": ["array", "null"],
                                        "items": {"$ref": "#/components/schemas/ChannelSpeakers"}
                                    },
                                    "draft_hints": {"type": "boolean", "default": false},
                                    "keyterms": {
                                        "type": ["array", "null"],
                                        "maxItems": 128,
                                        "items": {"$ref": "#/components/schemas/KeytermEntry"}
                                    },
                                    "prompt": {"type": ["string", "null"], "maxLength": 512},
                                    "filter_filler_words": {"type": "boolean", "default": false},
                                    "find_replace": {
                                        "type": ["array", "null"],
                                        "items": {"$ref": "#/components/schemas/FindReplaceEntry"}
                                    },
                                    "mode": {
                                        "type": ["string", "null"],
                                        "description": "Premade mode name: pharmaceutical or legal."
                                    },
                                    "qa_flag_threshold": {"type": ["number", "null"], "minimum": 0, "maximum": 1},
                                    "speaker_source": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/NamedSpeakerSource"},
                                            {"type": "null"}
                                        ]
                                    },
                                    "compliance": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/CompliancePolicyInput"},
                                            {"$ref": "#/components/schemas/CompliancePolicy"}
                                        ]
                                    }
                                }
                            },
                            "ModelPurpose": {
                                "type": "string",
                                "enum": ["asr", "diarization", "embedding"]
                            },
                            "ModelStatus": {
                                "type": "string",
                                "enum": ["succeeded", "failed", "skipped"]
                            },
                            "ModelProvenance": {
                                "type": "object",
                                "required": ["model", "version", "purpose", "status", "error", "manifest_id"],
                                "properties": {
                                    "model": {"type": "string"},
                                    "version": {"type": "string"},
                                    "purpose": {"$ref": "#/components/schemas/ModelPurpose"},
                                    "status": {"$ref": "#/components/schemas/ModelStatus"},
                                    "error": {"type": ["string", "null"]},
                                    "manifest_id": {"type": ["string", "null"]}
                                }
                            },
                            "Transcript": {
                                "type": "object",
                                "required": ["status", "language", "utterances", "model_provenance"],
                                "properties": {
                                    "status": {"type": "string", "enum": ["provisional", "final", "superseded"]},
                                    "language": {"type": ["string", "null"]},
                                    "utterances": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/TranscriptUtterance"}
                                    },
                                    "model_provenance": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/ModelProvenance"}
                                    },
                                    "warnings": {
                                        "type": "array",
                                        "items": {"type": "string"}
                                    },
                                    "skipped_speaker_ids": {
                                        "type": "array",
                                        "items": {"type": "string"}
                                    }
                                }
                            },
                            "CorrectionSpan": {
                                "type": "object",
                                "required": [
                                    "utterance_id",
                                    "from_word_index",
                                    "to_word_index",
                                    "from_ms",
                                    "to_ms",
                                    "text",
                                    "kind"
                                ],
                                "properties": {
                                    "utterance_id": {"type": "string", "format": "uuid"},
                                    "from_word_id": {"type": ["string", "null"], "format": "uuid"},
                                    "to_word_id": {"type": ["string", "null"], "format": "uuid"},
                                    "from_word_index": {"type": "integer"},
                                    "to_word_index": {"type": "integer"},
                                    "from_ms": {"type": "integer"},
                                    "to_ms": {"type": "integer"},
                                    "old_text": {"type": "string"},
                                    "text": {"type": "string"},
                                    "kind": {"type": "string", "enum": ["replace", "insert", "delete"]}
                                }
                            },
                            "CorrectionEvent": {
                                "type": "object",
                                "required": ["window_id", "session_id", "window", "spans"],
                                "properties": {
                                    "window_id": {"type": "string", "format": "uuid"},
                                    "session_id": {"type": "string", "format": "uuid"},
                                    "window": {
                                        "type": "object",
                                        "required": ["start_ms", "end_ms"],
                                        "properties": {
                                            "start_ms": {"type": "integer"},
                                            "end_ms": {"type": "integer"}
                                        }
                                    },
                                    "spans": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/CorrectionSpan"}
                                    }
                                }
                            },
                            "DraftAnnotation": {
                                "type": "object",
                                "required": ["draft_id", "revision", "stream_id", "channel_index", "start_ms", "end_ms", "text"],
                                "properties": {
                                    "draft_id": {"type": ["string", "null"], "format": "uuid"},
                                    "revision": {"type": ["integer", "null"]},
                                    "stream_id": {"type": "integer"},
                                    "channel_index": {"type": "integer"},
                                    "start_ms": {"type": "integer"},
                                    "end_ms": {"type": "integer"},
                                    "text": {"type": "string"}
                                }
                            }
        }),
        json!({
                            "NewGrant": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["user_ref"],
                                "properties": {
                                    "user_ref": {"type": "string", "minLength": 1, "maxLength": 512},
                                    "role": {"type": "string", "enum": ["member", "viewer"]},
                                    "scopes": {"type": "array", "items": {"type": "string"}},
                                    "ttl_seconds": {"type": "integer"}
                                }
                            },
                            "CreatedGrant": {
                                "type": "object",
                                "required": ["id", "token", "user_ref"],
                                "properties": {
                                    "id": {"type": "string", "format": "uuid"},
                                    "token": {"type": "string"},
                                    "user_ref": {"type": "string"}
                                }
                            },
                            "RevokedGrant": {
                                "type": "object",
                                "required": ["revoked"],
                                "properties": {
                                    "revoked": {"type": "boolean"}
                                }
                            },
                            "CreateRecording": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["source"],
                                "properties": {
                                    "source": {"type": "string", "enum": ["live", "upload"]},
                                    "title": {"type": ["string", "null"]},
                                    "destination": {"type": "string"},
                                    "media_type": {"type": "string"},
                                    "policy": {"$ref": "#/components/schemas/TranscribePolicy"},
                                    "rolling_correction": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/RollingCorrectionConfig"},
                                            {"type": "null"}
                                        ]
                                    },
                                    "draft_mode": {"type": "string", "enum": ["server", "client"]},
                                    "expected_size_bytes": {"type": ["integer", "null"], "minimum": 0},
                                    "checksum_sha256": {
                                        "type": ["string", "null"],
                                        "pattern": "^[0-9a-fA-F]{64}$"
                                    },
                                    "grant": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/NewGrant"},
                                            {"type": "null"}
                                        ]
                                    }
                                }
                            },
                            "RecordingPart": {
                                "type": "object",
                                "required": [
                                    "stream_id",
                                    "channel_index",
                                    "status",
                                    "audio_id",
                                    "job_id",
                                    "job_status",
                                    "acked_chunks",
                                    "next_sequence",
                                    "bytes_acked",
                                    "revision",
                                    "transcript"
                                ],
                                "properties": {
                                    "stream_id": {"type": "integer"},
                                    "channel_index": {"type": "integer"},
                                    "status": {
                                        "type": "string",
                                        "enum": ["awaiting_upload", "uploading", "processing", "ready", "failed"]
                                    },
                                    "audio_id": {"type": ["string", "null"], "format": "uuid"},
                                    "job_id": {"type": ["string", "null"], "format": "uuid"},
                                    "job_status": {"type": ["string", "null"]},
                                    "acked_chunks": {"type": "integer"},
                                    "next_sequence": {"type": "integer"},
                                    "bytes_acked": {"type": "integer"},
                                    "revision": {"type": "integer"},
                                    "transcript": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/Transcript"},
                                            {"type": "null"}
                                        ]
                                    }
                                }
                            },
                            "Recording": {
                                "type": "object",
                                "required": [
                                    "id",
                                    "source",
                                    "title",
                                    "created_at",
                                    "status",
                                    "session_id",
                                    "destination",
                                    "media_type",
                                    "policy",
                                    "draft_mode",
                                    "expected_size_bytes",
                                    "checksum_sha256",
                                    "uploaded_bytes",
                                    "parts",
                                    "provisional",
                                    "drafts",
                                    "event_cursor",
                                    "stream_url",
                                    "events_url",
                                    "chunk_url",
                                    "finalize_url"
                                ],
                                "properties": {
                                    "id": {"type": "string", "format": "uuid"},
                                    "source": {"type": "string", "enum": ["live", "upload"]},
                                    "title": {"type": ["string", "null"]},
                                    "created_at": {"type": "string", "format": "date-time"},
                                    "status": {
                                        "type": "string",
                                        "enum": ["recording", "uploading", "processing", "ready", "partial", "failed"]
                                    },
                                    "session_id": {"type": "string", "format": "uuid"},
                                    "destination": {"type": "string"},
                                    "media_type": {"type": "string"},
                                    "policy": {"$ref": "#/components/schemas/TranscribePolicy"},
                                    "draft_mode": {"type": "string", "enum": ["server", "client"]},
                                    "expected_size_bytes": {"type": ["integer", "null"]},
                                    "checksum_sha256": {"type": ["string", "null"]},
                                    "uploaded_bytes": {"type": "integer"},
                                    "parts": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/RecordingPart"}
                                    },
                                    "provisional": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/Transcript"},
                                            {"type": "null"}
                                        ]
                                    },
                                    "drafts": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/DraftAnnotation"}
                                    },
                                    "event_cursor": {"type": "integer"},
                                    "stream_url": {"type": "string"},
                                    "events_url": {"type": "string"},
                                    "chunk_url": {"type": "string"},
                                    "finalize_url": {"type": "string"}
                                }
                            }
        }),
        json!({
                            "CreatedRecording": {
                                "type": "object",
                                "required": [
                                    "id",
                                    "source",
                                    "title",
                                    "created_at",
                                    "status",
                                    "session_id",
                                    "destination",
                                    "media_type",
                                    "policy",
                                    "draft_mode",
                                    "expected_size_bytes",
                                    "checksum_sha256",
                                    "uploaded_bytes",
                                    "parts",
                                    "provisional",
                                    "drafts",
                                    "event_cursor",
                                    "stream_url",
                                    "events_url",
                                    "chunk_url",
                                    "finalize_url"
                                ],
                                "properties": {
                                    "id": {"type": "string", "format": "uuid"},
                                    "source": {"type": "string", "enum": ["live", "upload"]},
                                    "title": {"type": ["string", "null"]},
                                    "created_at": {"type": "string", "format": "date-time"},
                                    "status": {
                                        "type": "string",
                                        "enum": ["recording", "uploading", "processing", "ready", "partial", "failed"]
                                    },
                                    "session_id": {"type": "string", "format": "uuid"},
                                    "destination": {"type": "string"},
                                    "media_type": {"type": "string"},
                                    "policy": {"$ref": "#/components/schemas/TranscribePolicy"},
                                    "draft_mode": {"type": "string", "enum": ["server", "client"]},
                                    "expected_size_bytes": {"type": ["integer", "null"]},
                                    "checksum_sha256": {"type": ["string", "null"]},
                                    "uploaded_bytes": {"type": "integer"},
                                    "parts": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/RecordingPart"}
                                    },
                                    "provisional": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/Transcript"},
                                            {"type": "null"}
                                        ]
                                    },
                                    "drafts": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/DraftAnnotation"}
                                    },
                                    "event_cursor": {"type": "integer"},
                                    "stream_url": {"type": "string"},
                                    "events_url": {"type": "string"},
                                    "chunk_url": {"type": "string"},
                                    "finalize_url": {"type": "string"},
                                    "grant": {"$ref": "#/components/schemas/CreatedGrant"}
                                }
                            },
                            "RecordingSummary": {
                                "type": "object",
                                "required": ["id", "source", "title", "status", "created_at", "parts", "event_cursor"],
                                "properties": {
                                    "id": {"type": "string", "format": "uuid"},
                                    "source": {"type": "string", "enum": ["live", "upload"]},
                                    "title": {"type": ["string", "null"]},
                                    "status": {
                                        "type": "string",
                                        "enum": ["recording", "uploading", "processing", "ready", "partial", "failed"]
                                    },
                                    "created_at": {"type": "string", "format": "date-time"},
                                    "parts": {
                                        "type": "array",
                                        "items": {
                                            "type": "object",
                                            "required": ["stream_id", "channel_index", "status"],
                                            "properties": {
                                                "stream_id": {"type": "integer"},
                                                "channel_index": {"type": "integer"},
                                                "status": {
                                                    "type": "string",
                                                    "enum": ["awaiting_upload", "uploading", "processing", "ready", "failed"]
                                                }
                                            }
                                        }
                                    },
                                    "event_cursor": {"type": "integer"}
                                }
                            },
                            "RecordingPage": {
                                "type": "object",
                                "required": ["items", "next_cursor"],
                                "properties": {
                                    "items": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/RecordingSummary"}
                                    },
                                    "next_cursor": {"type": ["string", "null"], "format": "uuid"}
                                }
                            },
                            "RecordingTranscriptPart": {
                                "type": "object",
                                "required": ["stream_id", "channel_index", "status", "revision", "transcript"],
                                "properties": {
                                    "stream_id": {"type": "integer"},
                                    "channel_index": {"type": "integer"},
                                    "status": {
                                        "type": "string",
                                        "enum": ["awaiting_upload", "uploading", "processing", "ready", "failed"]
                                    },
                                    "revision": {"type": "integer"},
                                    "transcript": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/Transcript"},
                                            {"type": "null"}
                                        ]
                                    }
                                }
                            },
                            "RecordingTranscript": {
                                "type": "object",
                                "required": ["recording_id", "status", "parts", "provisional", "drafts"],
                                "properties": {
                                    "recording_id": {"type": "string", "format": "uuid"},
                                    "status": {
                                        "type": "string",
                                        "enum": ["recording", "uploading", "processing", "ready", "partial", "failed"]
                                    },
                                    "parts": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/RecordingTranscriptPart"}
                                    },
                                    "provisional": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/Transcript"},
                                            {"type": "null"}
                                        ]
                                    },
                                    "drafts": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/DraftAnnotation"}
                                    }
                                }
                            }
        }),
        json!({
                            "TranscriptRevision": {
                                "type": "object",
                                "required": ["stream_id", "channel_index", "revision", "status", "transcript", "created_at"],
                                "properties": {
                                    "stream_id": {"type": "integer"},
                                    "channel_index": {"type": "integer"},
                                    "revision": {"type": "integer"},
                                    "status": {"type": "string", "enum": ["final", "superseded"]},
                                    "transcript": {"$ref": "#/components/schemas/Transcript"},
                                    "created_at": {"type": "string", "format": "date-time"}
                                }
                            },
                            "TranscriptRevisions": {
                                "type": "object",
                                "required": ["revisions"],
                                "properties": {
                                    "revisions": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/TranscriptRevision"}
                                    }
                                }
                            },
                            "RetryRecordingTranscription": {
                                "type": "object",
                                "additionalProperties": false,
                                "properties": {
                                    "policy": {"$ref": "#/components/schemas/TranscribePolicy"},
                                }
                            },
                            "FinalizeRecording": {
                                "type": "object",
                                "additionalProperties": false,
                                "properties": {
                                    "checksum_sha256": {"type": "string", "pattern": "^[0-9a-fA-F]{64}$"}
                                }
                            },
                            "JobIds": {
                                "type": "object",
                                "required": ["job_ids"],
                                "properties": {
                                    "job_ids": {
                                        "type": "array",
                                        "items": {"type": "string", "format": "uuid"}
                                    }
                                }
                            },
                            "RecordingEvent": {
                                "type": "object",
                                "required": ["id", "type", "data"],
                                "properties": {
                                    "id": {"type": "integer"},
                                    "type": {"type": "string"},
                                    "data": {}
                                }
                            },
                            "RecordingEvents": {
                                "type": "object",
                                "required": ["event_cursor", "events"],
                                "properties": {
                                    "event_cursor": {"type": "integer"},
                                    "events": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/RecordingEvent"}
                                    }
                                }
                            },
                            "ChunkAck": {
                                "type": "object",
                                "required": [
                                    "type",
                                    "stream_id",
                                    "channel_index",
                                    "sequence_index",
                                    "watermark",
                                    "bytes_acked"
                                ],
                                "properties": {
                                    "type": {"type": "string", "enum": ["chunk_ack"]},
                                    "stream_id": {"type": "integer"},
                                    "channel_index": {"type": "integer"},
                                    "sequence_index": {"type": "integer"},
                                    "watermark": {"type": "integer"},
                                    "bytes_acked": {"type": "integer"}
                                }
                            },
                            "CreateLiveTicket": {
                                "oneOf": [
                                    {
                                        "type": "object",
                                        "required": ["resource_kind", "resource_id", "operation"],
                                        "additionalProperties": false,
                                        "properties": {
                                            "resource_kind": {"const": "recording"},
                                            "resource_id": {"type": "string", "format": "uuid"},
                                            "operation": {"type": "string", "enum": ["stream", "events"]}
                                        }
                                    },
                                    {
                                        "type": "object",
                                        "required": ["resource_kind", "resource_id", "operation"],
                                        "additionalProperties": false,
                                        "properties": {
                                            "resource_kind": {"const": "conversation"},
                                            "resource_id": {"type": "string", "format": "uuid"},
                                            "operation": {"const": "stream"}
                                        }
                                    }
                                ]
                            },
                            "LiveTicket": {
                                "type": "object",
                                "required": ["ticket", "url", "expires_in_seconds"],
                                "properties": {
                                    "ticket": {"type": "string"},
                                    "url": {"type": "string"},
                                    "expires_in_seconds": {"type": "integer"}
                                }
                            },
                            "AddedSpeakerSample": {
                                "type": "object",
                                "required": ["id", "audio_id"],
                                "properties": {
                                    "id": {"type": "string", "format": "uuid"},
                                    "audio_id": {"type": "string", "format": "uuid"}
                                }
                            }
        }),
        json!({
                            "TtsRequest": {
                                "type": "object",
                                "required": ["text"],
                                "additionalProperties": false,
                                "properties": {
                                    "text": {"type": "string", "minLength": 1, "maxLength": 10000},
                                    "language": {"type": "string"},
                                    "voice": {"type": "string"}
                                }
                            },
                            "SessionTranscriptEntry": {
                                "type": "object",
                                "required": ["stream_id", "channel_index", "transcript"],
                                "properties": {
                                    "stream_id": {"type": ["integer", "null"]},
                                    "channel_index": {"type": ["integer", "null"]},
                                    "transcript": {"$ref": "#/components/schemas/Transcript"}
                                }
                            },
                            "SessionTranscript": {
                                "type": "object",
                                "required": [
                                    "session_id",
                                    "status",
                                    "final_job_id",
                                    "transcript",
                                    "transcripts",
                                    "provisional"
                                ],
                                "properties": {
                                    "session_id": {"type": "string", "format": "uuid"},
                                    "status": {"type": "string", "enum": ["open", "closed"]},
                                    "final_job_id": {"type": ["string", "null"], "format": "uuid"},
                                    "transcript": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/Transcript"},
                                            {"type": "null"}
                                        ]
                                    },
                                    "transcripts": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/SessionTranscriptEntry"}
                                    },
                                    "provisional": {
                                        "anyOf": [
                                            {"$ref": "#/components/schemas/Transcript"},
                                            {"type": "null"}
                                        ]
                                    },
                                    "provisional_transcripts": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/SessionTranscriptEntry"}
                                    }
                                }
                            },
                            "Conversation": {
                                "type": "object",
                                "required": ["id", "session_id", "state", "config"],
                                "properties": {
                                    "id": {"type": "string", "format": "uuid"},
                                    "session_id": {"type": "string", "format": "uuid"},
                                    "state": {"type": "string", "enum": ["active", "stopped"]},
                                    "config": {"type": "object", "additionalProperties": true}
                                }
                            },
                            "CreateTurn": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["text"],
                                "properties": {
                                    "text": {"type": "string", "minLength": 1, "pattern": "\\S"}
                                }
                            },
                            "CreatedTurn": {
                                "type": "object",
                                "required": ["turn_id", "reply", "audio_url"],
                                "properties": {
                                    "turn_id": {"type": "string", "format": "uuid"},
                                    "reply": {"type": "string"},
                                    "audio_url": {"type": "string"}
                                }
                            }
        }),
        json!({
            "OpenApiDocument": {
                "type": "object",
                "additionalProperties": true
            },
            "UploadedAudio": {
                "type": "object",
                "required": ["id", "size_bytes", "recording_id"],
                "properties": {
                    "id": {"type": "string", "format": "uuid"},
                    "size_bytes": {"type": "integer"},
                    "recording_id": {"type": "string", "format": "uuid"}
                }
            },
            "ModelFileDescriptor": {
                "type": "object",
                "required": ["name", "url", "sha256", "media_type", "size_bytes"],
                "properties": {
                    "name": {"type": "string"},
                    "url": {"type": "string"},
                    "sha256": {"type": "string"},
                    "media_type": {"type": "string"},
                    "size_bytes": {"type": ["integer", "null"]}
                }
            },
            "ModelDescriptor": {
                "type": "object",
                "required": [
                    "id",
                    "name",
                    "version",
                    "languages",
                    "detects_language",
                    "memory_bytes",
                    "license",
                    "attribution",
                    "files",
                ],
                "properties": {
                    "id": {"type": "string"},
                    "name": {"type": "string"},
                    "version": {"type": "string"},
                    "languages": {"type": "array", "items": {"type": "string"}},
                    "detects_language": {"type": "boolean"},
                    "memory_bytes": {"type": ["integer", "null"]},
                    "license": {"type": ["string", "null"]},
                    "attribution": {"type": ["string", "null"]},
                    "files": {
                        "type": "array",
                        "items": {"$ref": "#/components/schemas/ModelFileDescriptor"}
                    }
                }
            },
            "ModelManifest": {
                "type": "object",
                "required": ["models"],
                "properties": {
                    "models": {
                        "type": "array",
                        "items": {"$ref": "#/components/schemas/ModelDescriptor"}
                    }
                }
            },
            "CreateTtsResource": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "grant": {
                        "anyOf": [
                            {"$ref": "#/components/schemas/NewGrant"},
                            {"type": "null"}
                        ]
                    }
                }
            },
            "CreatedTtsResource": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": {"type": "string", "format": "uuid"},
                    "grant": {"$ref": "#/components/schemas/CreatedGrant"}
                }
            },
            "VerifiedWebhookEndpoint": {
                "type": "object",
                "required": ["dns_challenge"],
                "properties": {
                    "dns_challenge": {
                        "type": "object",
                        "required": ["name", "value", "required"],
                        "properties": {
                            "name": {"type": "string"},
                            "value": {"type": "string"},
                            "required": {"type": "boolean"}
                        }
                    }
                }
            },
            "RotateWebhookSecretResult": {
                "type": "object",
                "required": ["secret", "previous_secret_expires_in"],
                "properties": {
                    "secret": {"type": "string"},
                    "previous_secret_expires_in": {"type": "integer"}
                }
            },
            "RedeliveredWebhook": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": {"type": "string", "format": "uuid"}
                }
            }
        }),
    ];
    for chunk in extra {
        if let (Some(target), Some(source)) = (schemas.as_object_mut(), chunk.as_object()) {
            target.extend(source.clone());
        }
    }
    schemas
}

pub fn public_document() -> Value {
    use OperationSpec as Op;
    document(&[
        Op::new("/health", "get", "health", "Check server health", "system"),
        Op::new("/ready", "get", "ready", "Check server readiness", "system"),
        Op::new(
            "/openapi/public.json",
            "get",
            "openapiPublic",
            "Fetch the public OpenAPI document",
            "system",
        )
        .json_response("OpenApiDocument"),
        Op::new(
            "/v1/models",
            "get",
            "listModels",
            "List model downloads",
            "models",
        )
        .json_response("ModelManifest"),
        Op::new(
            "/v1/models/{model_id}/files/{file_name}",
            "get",
            "getModelFile",
            "Download a model file",
            "models",
        )
        .binary_response("application/octet-stream"),
        Op::new(
            "/v1/audio",
            "post",
            "uploadAudio",
            "Upload complete audio",
            "audio",
        )
        .binary_request("application/octet-stream")
        .json_response("UploadedAudio"),
        Op::new(
            "/v1/jobs",
            "post",
            "createJob",
            "Create a transcription job",
            "jobs",
        )
        .json_request("CreateJob")
        .json_response("CreatedJob")
        .idempotent(),
        Op::new("/v1/jobs/{job_id}", "get", "getJob", "Get a job", "jobs").json_response("Job"),
        Op::new(
            "/v1/audit-records",
            "get",
            "listAuditRecords",
            "List model audit records",
            "audit",
        )
        .query(&[
            ("session_id", "uuid"),
            ("model", "string"),
            ("checksum", "string"),
            ("override", "boolean"),
            ("override_reason", "string"),
            ("purpose", "string"),
            ("limit", "integer"),
        ])
        .json_response("ModelAuditRecordList"),
        Op::new(
            "/v1/sessions",
            "post",
            "createSession",
            "Create a live session",
            "sessions",
        )
        .json_request("CreateSession")
        .json_response("CreatedSession")
        .idempotent(),
        Op::new(
            "/v1/sessions/{session_id}",
            "get",
            "getSession",
            "Get a session",
            "sessions",
        )
        .json_response("Session"),
        Op::new(
            "/v1/sessions/{session_id}/stream",
            "get",
            "attachSessionStream",
            "Attach the session WebSocket",
            "sessions",
        )
        .websocket(),
        Op::new(
            "/v1/sessions/{session_id}/transcript",
            "get",
            "getSessionTranscript",
            "Get a session transcript",
            "sessions",
        )
        .json_response("SessionTranscript"),
        Op::new(
            "/v1/recordings",
            "get",
            "listRecordings",
            "List recordings",
            "recordings",
        )
        .json_response("RecordingPage"),
        Op::new(
            "/v1/recordings",
            "post",
            "createRecording",
            "Create a recording",
            "recordings",
        )
        .json_request("CreateRecording")
        .json_response("CreatedRecording")
        .idempotent(),
        Op::new(
            "/v1/recordings/{recording_id}",
            "get",
            "getRecording",
            "Get a recording",
            "recordings",
        )
        .json_response("Recording"),
        Op::new(
            "/v1/recordings/{recording_id}",
            "delete",
            "deleteRecording",
            "Delete a recording",
            "recordings",
        )
        .status(204),
        Op::new(
            "/v1/recordings/{recording_id}/transcript",
            "get",
            "getRecordingTranscript",
            "Get a canonical transcript",
            "transcripts",
        )
        .json_response("RecordingTranscript"),
        Op::new(
            "/v1/recordings/{recording_id}/transcript/revisions",
            "get",
            "listTranscriptRevisions",
            "List final transcript revisions",
            "transcripts",
        )
        .json_response("TranscriptRevisions"),
        Op::new(
            "/v1/recordings/{recording_id}/audio",
            "get",
            "getRecordingAudio",
            "Read or download recording audio",
            "recordings",
        )
        .binary_response("application/octet-stream"),
        Op::new(
            "/v1/recordings/{recording_id}/transcriptions",
            "post",
            "retranscribeRecording",
            "Request another transcription",
            "transcripts",
        )
        .json_request("RetryRecordingTranscription")
        .json_response("JobIds")
        .idempotent(),
        Op::new(
            "/v1/recordings/{recording_id}/events",
            "get",
            "listRecordingEvents",
            "List recording events",
            "recordings",
        )
        .json_response("RecordingEvents"),
        Op::new(
            "/v1/recordings/{recording_id}/events/stream",
            "get",
            "streamRecordingEvents",
            "Stream recording events over WebSocket",
            "recordings",
        )
        .websocket(),
        Op::new(
            "/v1/recordings/{recording_id}/stream",
            "get",
            "streamRecordingInput",
            "Stream recording input over WebSocket",
            "recordings",
        )
        .websocket(),
        Op::new(
            "/v1/recordings/{recording_id}/chunks",
            "post",
            "uploadRecordingChunk",
            "Upload a framed audio chunk",
            "recordings",
        )
        .binary_request("application/octet-stream")
        .json_response("ChunkAck"),
        Op::new(
            "/v1/recordings/{recording_id}/finalize",
            "post",
            "finalizeRecording",
            "Finalize a recording",
            "recordings",
        )
        .json_request("FinalizeRecording")
        .json_response("JobIds"),
        Op::new(
            "/v1/recordings/{recording_id}/grants",
            "post",
            "createRecordingGrant",
            "Create a resource grant",
            "grants",
        )
        .json_request("NewGrant")
        .json_response("CreatedGrant")
        .idempotent(),
        Op::new(
            "/v1/grants/{grant_id}",
            "delete",
            "revokeGrant",
            "Revoke a resource grant",
            "grants",
        )
        .json_response("RevokedGrant")
        .idempotent(),
        Op::new(
            "/v1/live-tickets",
            "post",
            "createLiveTicket",
            "Create a single-use WebSocket ticket",
            "grants",
        )
        .json_request("CreateLiveTicket")
        .json_response("LiveTicket")
        .idempotent(),
        Op::new(
            "/v1/speakers",
            "post",
            "createSpeaker",
            "Create a speaker",
            "speakers",
        )
        .json_request("CreateSpeaker")
        .json_response("CreatedSpeaker")
        .idempotent(),
        Op::new(
            "/v1/speakers/{speaker_id}",
            "get",
            "getSpeaker",
            "Get a speaker",
            "speakers",
        )
        .json_response("Speaker"),
        Op::new(
            "/v1/speakers/{speaker_id}",
            "delete",
            "deleteSpeaker",
            "Delete a speaker",
            "speakers",
        )
        .status(204),
        Op::new(
            "/v1/speakers/{speaker_id}/grants",
            "post",
            "createSpeakerGrant",
            "Create a speaker grant",
            "grants",
        )
        .json_request("NewGrant")
        .json_response("CreatedGrant")
        .idempotent(),
        Op::new(
            "/v1/speakers/{speaker_id}/samples",
            "post",
            "addSpeakerSample",
            "Add a speaker sample",
            "speakers",
        )
        .binary_request("application/octet-stream")
        .json_response("AddedSpeakerSample"),
        Op::new(
            "/v1/speakers/{speaker_id}/samples/{sample_id}",
            "delete",
            "deleteSpeakerSample",
            "Delete a speaker sample",
            "speakers",
        )
        .status(204),
        Op::new(
            "/v1/tts/stream",
            "post",
            "streamTts",
            "Synthesize speech",
            "tts",
        )
        .json_request("TtsRequest")
        .binary_response("audio/wav")
        .status(202),
        Op::new(
            "/v1/tts/requests",
            "post",
            "createTtsResource",
            "Create a grant-addressable TTS request",
            "tts",
        )
        .json_request("CreateTtsResource")
        .json_response("CreatedTtsResource")
        .idempotent(),
        Op::new(
            "/v1/tts/requests/{request_id}/grants",
            "post",
            "createTtsGrant",
            "Create a TTS request grant",
            "grants",
        )
        .json_request("NewGrant")
        .json_response("CreatedGrant")
        .idempotent(),
        Op::new(
            "/v1/tts/requests/{request_id}/stream",
            "post",
            "streamExistingTts",
            "Synthesize speech for an existing TTS request",
            "tts",
        )
        .json_request("TtsRequest")
        .binary_response("audio/wav")
        .status(202),
        Op::new(
            "/v1/tts/stream/{request_id}/cancel",
            "post",
            "cancelTts",
            "Cancel synthesis",
            "tts",
        )
        .status(204),
        Op::new(
            "/v1/conversations",
            "post",
            "createConversation",
            "Create a conversation",
            "conversations",
        )
        .json_request("CreateConversation")
        .json_response("CreatedConversation")
        .idempotent(),
        Op::new(
            "/v1/conversations/{conversation_id}",
            "get",
            "getConversation",
            "Get a conversation",
            "conversations",
        )
        .json_response("Conversation"),
        Op::new(
            "/v1/conversations/{conversation_id}/stop",
            "post",
            "stopConversation",
            "Stop a conversation",
            "conversations",
        )
        .status(204)
        .idempotent(),
        Op::new(
            "/v1/conversations/{conversation_id}/stream",
            "get",
            "attachConversationStream",
            "Attach the conversation WebSocket",
            "conversations",
        )
        .websocket(),
        Op::new(
            "/v1/conversations/{conversation_id}/turns",
            "post",
            "createTurn",
            "Create a conversation turn",
            "conversations",
        )
        .json_request("CreateTurn")
        .json_response("CreatedTurn")
        .idempotent(),
        Op::new(
            "/v1/conversations/{conversation_id}/turns/{turn_id}/audio",
            "post",
            "uploadTurnAudio",
            "Synthesize spoken audio for a turn",
            "conversations",
        )
        .binary_response("audio/wav")
        .status(202),
        Op::new(
            "/v1/conversations/{conversation_id}/grants",
            "post",
            "createConversationGrant",
            "Create a conversation grant",
            "grants",
        )
        .json_request("NewGrant")
        .json_response("CreatedGrant")
        .idempotent(),
        Op::new(
            "/v1/webhook-endpoints",
            "get",
            "listWebhookEndpoints",
            "List webhook destinations",
            "webhooks",
        )
        .json_response("WebhookEndpointList"),
        Op::new(
            "/v1/webhook-endpoints",
            "post",
            "createWebhookEndpoint",
            "Create a webhook destination",
            "webhooks",
        )
        .json_request("CreateWebhookEndpoint")
        .json_response("CreatedWebhookEndpoint")
        .status(201)
        .idempotent(),
        Op::new(
            "/v1/webhook-endpoints/{endpoint_id}",
            "delete",
            "deleteWebhookEndpoint",
            "Delete a webhook destination",
            "webhooks",
        )
        .status(204),
        Op::new(
            "/v1/webhook-endpoints/{endpoint_id}/verify",
            "post",
            "verifyWebhookEndpoint",
            "Send an endpoint verification challenge",
            "webhooks",
        )
        .json_response("VerifiedWebhookEndpoint")
        .status(202)
        .idempotent(),
        Op::new(
            "/v1/webhook-endpoints/{endpoint_id}/rotate-secret",
            "post",
            "rotateWebhookSecret",
            "Rotate a destination signing secret",
            "webhooks",
        )
        .json_response("RotateWebhookSecretResult")
        .idempotent(),
        Op::new(
            "/v1/webhook-deliveries",
            "get",
            "listWebhookDeliveries",
            "List recent webhook deliveries",
            "webhooks",
        )
        .json_response("WebhookDeliveryList"),
        Op::new(
            "/v1/webhook-deliveries/{delivery_id}/redeliver",
            "post",
            "redeliverWebhook",
            "Create a fresh delivery for an event",
            "webhooks",
        )
        .json_response("RedeliveredWebhook")
        .status(202)
        .idempotent(),
    ])
}

pub fn admin_document() -> Value {
    use OperationSpec as Op;
    document(&[
        Op::new(
            "/openapi/admin.json",
            "get",
            "openapiAdmin",
            "Fetch the admin OpenAPI document",
            "admin",
        )
        .json_response("OpenApiDocument"),
        Op::new(
            "/v1/admin/tenants",
            "post",
            "createTenant",
            "Create a tenant",
            "admin",
        ),
        Op::new(
            "/v1/admin/apps",
            "post",
            "createApp",
            "Create an app",
            "admin",
        ),
        Op::new(
            "/v1/admin/apps/{app_id}/keys",
            "post",
            "createAppKey",
            "Create an app API key",
            "admin",
        ),
        Op::new(
            "/v1/admin/keys/{key_id}",
            "delete",
            "revokeKey",
            "Revoke an API key",
            "admin",
        ),
        Op::new(
            "/v1/admin/apps/{app_id}/destinations",
            "post",
            "allowDestination",
            "Allow an audio destination",
            "admin",
        ),
        Op::new(
            "/v1/admin/apps/{app_id}/speaker-sources",
            "post",
            "allowSpeakerSource",
            "Allow a named speaker source",
            "admin",
        ),
        Op::new(
            "/v1/admin/oidc-identities",
            "post",
            "bindOidcIdentity",
            "Bind an OIDC identity",
            "admin",
        ),
        Op::new(
            "/v1/admin/worker-keys",
            "post",
            "createWorkerKey",
            "Create a worker credential",
            "admin",
        ),
        Op::new(
            "/v1/admin/quotas",
            "post",
            "setQuota",
            "Set a quota policy",
            "admin",
        ),
    ])
}

pub(crate) async fn public_openapi() -> Json<Value> {
    Json(public_document())
}

pub(crate) async fn admin_openapi(
    State(_state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::Admin)?;
    Ok(Json(admin_document()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema<'a>(doc: &'a Value, reference: &str) -> &'a Value {
        let name = reference
            .strip_prefix("#/components/schemas/")
            .unwrap_or_else(|| panic!("unexpected schema reference {reference}"));
        &doc["components"]["schemas"][name]
    }

    fn assert_refs_resolve(value: &Value, doc: &Value) {
        match value {
            Value::Object(map) => {
                if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
                    assert!(
                        schema(doc, reference).is_object(),
                        "unresolved schema reference {reference}"
                    );
                }
                for child in map.values() {
                    assert_refs_resolve(child, doc);
                }
            }
            Value::Array(items) => {
                for item in items {
                    assert_refs_resolve(item, doc);
                }
            }
            _ => {}
        }
    }

    fn success_response<'a>(doc: &'a Value, path: &str, method: &str) -> &'a Value {
        let responses = doc["paths"][path][method]["responses"]
            .as_object()
            .unwrap_or_else(|| panic!("missing responses for {method} {path}"));
        let status = responses
            .keys()
            .find(|status| status.starts_with('2'))
            .unwrap_or_else(|| panic!("missing success response for {method} {path}"));
        &responses[status]
    }

    fn response_ref<'a>(doc: &'a Value, path: &str, method: &str) -> &'a str {
        success_response(doc, path, method)["content"]["application/json"]["schema"]["$ref"]
            .as_str()
            .unwrap_or_else(|| panic!("missing response schema for {method} {path}"))
    }

    fn request_ref<'a>(doc: &'a Value, path: &str, method: &str) -> &'a str {
        doc["paths"][path][method]["requestBody"]["content"]["application/json"]["schema"]["$ref"]
            .as_str()
            .unwrap_or_else(|| panic!("missing request schema for {method} {path}"))
    }

    fn assert_required(schema: &Value, fields: &[&str]) {
        let required = schema["required"]
            .as_array()
            .expect("schema has required array");
        for field in fields {
            assert!(
                required.iter().any(|value| value == field),
                "schema missing required field {field}"
            );
        }
    }

    #[test]
    fn public_and_admin_refs_resolve() {
        for doc in [public_document(), admin_document()] {
            assert_refs_resolve(&doc, &doc);
        }
    }

    #[test]
    fn list_endpoints_use_array_or_page_schemas() {
        let doc = public_document();

        let recordings = schema(&doc, response_ref(&doc, "/v1/recordings", "get"));
        assert_eq!(recordings["type"], "object");
        assert_eq!(recordings["properties"]["items"]["type"], "array");
        assert_eq!(
            recordings["properties"]["items"]["items"]["$ref"],
            "#/components/schemas/RecordingSummary"
        );
        assert_required(recordings, &["items", "next_cursor"]);

        let endpoints = schema(&doc, response_ref(&doc, "/v1/webhook-endpoints", "get"));
        assert_eq!(endpoints["type"], "array");
        assert_eq!(
            endpoints["items"]["$ref"],
            "#/components/schemas/WebhookEndpoint"
        );

        let deliveries = schema(&doc, response_ref(&doc, "/v1/webhook-deliveries", "get"));
        assert_eq!(deliveries["type"], "array");
        assert_eq!(
            deliveries["items"]["$ref"],
            "#/components/schemas/WebhookDelivery"
        );
    }

    #[test]
    fn public_operations_reference_typed_contracts() {
        let doc = public_document();
        let contracts = [
            (
                "/v1/sessions/{session_id}/transcript",
                "get",
                None,
                Some("SessionTranscript"),
            ),
            ("/v1/recordings", "get", None, Some("RecordingPage")),
            (
                "/v1/recordings",
                "post",
                Some("CreateRecording"),
                Some("CreatedRecording"),
            ),
            (
                "/v1/recordings/{recording_id}",
                "get",
                None,
                Some("Recording"),
            ),
            (
                "/v1/recordings/{recording_id}/transcript",
                "get",
                None,
                Some("RecordingTranscript"),
            ),
            (
                "/v1/recordings/{recording_id}/transcript/revisions",
                "get",
                None,
                Some("TranscriptRevisions"),
            ),
            (
                "/v1/recordings/{recording_id}/transcriptions",
                "post",
                Some("RetryRecordingTranscription"),
                Some("JobIds"),
            ),
            (
                "/v1/recordings/{recording_id}/events",
                "get",
                None,
                Some("RecordingEvents"),
            ),
            (
                "/v1/recordings/{recording_id}/finalize",
                "post",
                Some("FinalizeRecording"),
                Some("JobIds"),
            ),
            (
                "/v1/recordings/{recording_id}/grants",
                "post",
                Some("NewGrant"),
                Some("CreatedGrant"),
            ),
            (
                "/v1/grants/{grant_id}",
                "delete",
                None,
                Some("RevokedGrant"),
            ),
            (
                "/v1/live-tickets",
                "post",
                Some("CreateLiveTicket"),
                Some("LiveTicket"),
            ),
            (
                "/v1/speakers/{speaker_id}/grants",
                "post",
                Some("NewGrant"),
                Some("CreatedGrant"),
            ),
            (
                "/v1/tts/requests",
                "post",
                Some("CreateTtsResource"),
                Some("CreatedTtsResource"),
            ),
            (
                "/v1/tts/requests/{request_id}/grants",
                "post",
                Some("NewGrant"),
                Some("CreatedGrant"),
            ),
            (
                "/v1/conversations/{conversation_id}",
                "get",
                None,
                Some("Conversation"),
            ),
            (
                "/v1/conversations/{conversation_id}/turns",
                "post",
                Some("CreateTurn"),
                Some("CreatedTurn"),
            ),
            (
                "/v1/conversations/{conversation_id}/grants",
                "post",
                Some("NewGrant"),
                Some("CreatedGrant"),
            ),
            (
                "/v1/webhook-endpoints",
                "get",
                None,
                Some("WebhookEndpointList"),
            ),
            (
                "/v1/webhook-deliveries",
                "get",
                None,
                Some("WebhookDeliveryList"),
            ),
            (
                "/v1/webhook-endpoints/{endpoint_id}/verify",
                "post",
                None,
                Some("VerifiedWebhookEndpoint"),
            ),
            (
                "/v1/webhook-endpoints/{endpoint_id}/rotate-secret",
                "post",
                None,
                Some("RotateWebhookSecretResult"),
            ),
            (
                "/v1/webhook-deliveries/{delivery_id}/redeliver",
                "post",
                None,
                Some("RedeliveredWebhook"),
            ),
        ];
        for (path, method, request, response) in contracts {
            match request {
                Some(name) => {
                    assert_eq!(
                        request_ref(&doc, path, method),
                        format!("#/components/schemas/{name}").as_str()
                    );
                }
                None => {
                    assert!(
                        doc["paths"][path][method].get("requestBody").is_none(),
                        "unexpected request schema for {method} {path}"
                    );
                }
            }
            match response {
                Some(name) => {
                    assert_eq!(
                        response_ref(&doc, path, method),
                        format!("#/components/schemas/{name}").as_str()
                    );
                }
                None => {
                    assert!(
                        success_response(&doc, path, method)
                            .get("content")
                            .is_none(),
                        "unexpected response schema for {method} {path}"
                    );
                }
            }
        }
    }

    #[test]
    fn recording_transcript_and_conversation_shapes_match_handlers() {
        let doc = public_document();
        let schemas = &doc["components"]["schemas"];

        let create_recording = &schemas["CreateRecording"];
        assert_required(create_recording, &["source"]);
        assert_eq!(
            create_recording["properties"]["source"]["enum"],
            json!(["live", "upload"])
        );

        let recording = &schemas["Recording"];
        assert_required(
            recording,
            &[
                "id",
                "source",
                "title",
                "created_at",
                "status",
                "session_id",
                "destination",
                "media_type",
                "policy",
                "draft_mode",
                "expected_size_bytes",
                "checksum_sha256",
                "uploaded_bytes",
                "parts",
                "provisional",
                "drafts",
                "event_cursor",
                "stream_url",
                "events_url",
                "chunk_url",
                "finalize_url",
            ],
        );
        assert_eq!(
            recording["properties"]["parts"]["items"]["$ref"],
            "#/components/schemas/RecordingPart"
        );
        assert_eq!(
            recording["properties"]["drafts"]["items"]["$ref"],
            "#/components/schemas/DraftAnnotation"
        );

        let part = &schemas["RecordingPart"];
        assert_required(
            part,
            &[
                "stream_id",
                "channel_index",
                "status",
                "audio_id",
                "job_id",
                "job_status",
                "acked_chunks",
                "next_sequence",
                "bytes_acked",
                "revision",
                "transcript",
            ],
        );

        let created_recording = &schemas["CreatedRecording"];
        assert_eq!(
            created_recording["properties"]["grant"]["$ref"],
            "#/components/schemas/CreatedGrant"
        );

        let transcript = &schemas["Transcript"];
        assert_required(
            transcript,
            &["status", "language", "utterances", "model_provenance"],
        );
        assert_eq!(
            transcript["properties"]["utterances"]["items"]["$ref"],
            "#/components/schemas/TranscriptUtterance"
        );
        assert_eq!(
            transcript["properties"]["model_provenance"]["items"]["$ref"],
            "#/components/schemas/ModelProvenance"
        );
        assert_required(
            &schemas["ModelProvenance"],
            &[
                "model",
                "version",
                "purpose",
                "status",
                "error",
                "manifest_id",
            ],
        );
        let utterance = &schemas["TranscriptUtterance"];
        assert_required(
            utterance,
            &[
                "id",
                "start_ms",
                "end_ms",
                "text",
                "speaker",
                "words",
                "agreement_score",
                "flagged_for_review",
                "contested_spans",
            ],
        );
        assert_eq!(
            utterance["properties"]["words"]["items"]["$ref"],
            "#/components/schemas/TranscriptWord"
        );
        assert_eq!(
            utterance["properties"]["contested_spans"]["items"]["$ref"],
            "#/components/schemas/TranscriptContestedSpan"
        );
        assert_eq!(
            utterance["properties"]["keyterms"]["items"]["$ref"],
            "#/components/schemas/KeytermMatch"
        );

        let policy = &schemas["TranscribePolicy"];
        assert_eq!(
            policy["properties"]["keyterms"]["items"]["$ref"],
            "#/components/schemas/KeytermEntry"
        );
        assert_eq!(
            policy["properties"]["channel_speakers"]["items"]["$ref"],
            "#/components/schemas/ChannelSpeakers"
        );
        assert_eq!(
            policy["properties"]["replace_labels_in_transcript"]["default"],
            true
        );
        assert_eq!(
            schemas["ChannelSpeakers"]["properties"]["speaker_labels"]["additionalProperties"]["type"],
            "string"
        );
        assert!(
            schemas["CreateSpeaker"]["properties"]["candidate_names"]["items"]["type"] == "string"
        );
        assert_eq!(policy["properties"]["prompt"]["maxLength"], 512);
        assert_eq!(
            policy["properties"]["filter_filler_words"]["type"],
            "boolean"
        );
        assert_eq!(
            policy["properties"]["filter_filler_words"]["default"],
            false
        );
        assert_eq!(
            policy["properties"]["find_replace"]["items"]["$ref"],
            "#/components/schemas/FindReplaceEntry"
        );
        assert_eq!(
            policy["properties"]["mode"]["type"],
            serde_json::json!(["string", "null"])
        );
        assert_eq!(policy["properties"]["qa_flag_threshold"]["minimum"], 0);
        assert_eq!(policy["properties"]["qa_flag_threshold"]["maximum"], 1);
        let find_replace = &schemas["FindReplaceEntry"];
        assert_required(find_replace, &["key", "value"]);
        assert_eq!(find_replace["properties"]["replace"]["default"], false);
        assert_eq!(
            schemas["CreateJob"]["properties"]["policy"]["$ref"],
            "#/components/schemas/TranscribePolicy"
        );
        assert_eq!(
            schemas["CreateSession"]["properties"]["policy"]["$ref"],
            "#/components/schemas/TranscribePolicy"
        );
        assert_eq!(
            schemas["CreateRecording"]["properties"]["policy"]["$ref"],
            "#/components/schemas/TranscribePolicy"
        );

        let recording_transcript = &schemas["RecordingTranscript"];
        assert_required(
            recording_transcript,
            &["recording_id", "status", "parts", "provisional", "drafts"],
        );
        assert_eq!(
            recording_transcript["properties"]["parts"]["items"]["$ref"],
            "#/components/schemas/RecordingTranscriptPart"
        );

        let revisions = &schemas["TranscriptRevisions"];
        assert_required(revisions, &["revisions"]);
        assert_eq!(
            revisions["properties"]["revisions"]["items"]["$ref"],
            "#/components/schemas/TranscriptRevision"
        );

        let events = &schemas["RecordingEvents"];
        assert_required(events, &["event_cursor", "events"]);
        assert_eq!(
            events["properties"]["events"]["items"]["$ref"],
            "#/components/schemas/RecordingEvent"
        );
        assert_required(&schemas["RecordingEvent"], &["id", "type", "data"]);

        let chunk_ack = &schemas["ChunkAck"];
        assert_required(
            chunk_ack,
            &[
                "type",
                "stream_id",
                "channel_index",
                "sequence_index",
                "watermark",
                "bytes_acked",
            ],
        );
        assert_eq!(
            chunk_ack["properties"]["type"]["enum"],
            json!(["chunk_ack"])
        );

        let new_grant = &schemas["NewGrant"];
        assert_required(new_grant, &["user_ref"]);
        assert_required(&schemas["CreatedGrant"], &["id", "token", "user_ref"]);
        assert_required(&schemas["RevokedGrant"], &["revoked"]);

        let ticket = &schemas["CreateLiveTicket"];
        let options = ticket["oneOf"].as_array().expect("live ticket is a union");
        assert_eq!(options.len(), 2);
        assert_required(&options[0], &["resource_kind", "resource_id", "operation"]);
        assert_required(&options[1], &["resource_kind", "resource_id", "operation"]);
        assert_eq!(
            options[0]["properties"]["resource_kind"]["const"],
            "recording"
        );
        assert_eq!(
            options[0]["properties"]["operation"]["enum"],
            json!(["stream", "events"])
        );
        assert_eq!(
            options[1]["properties"]["resource_kind"]["const"],
            "conversation"
        );
        assert_eq!(options[1]["properties"]["operation"]["const"], "stream");
        assert_required(
            &schemas["LiveTicket"],
            &["ticket", "url", "expires_in_seconds"],
        );

        let tts = &schemas["TtsRequest"];
        assert_required(tts, &["text"]);
        assert_eq!(tts["additionalProperties"], false);

        let conversation = &schemas["Conversation"];
        assert_required(conversation, &["id", "session_id", "state", "config"]);
        assert_eq!(
            conversation["properties"]["state"]["enum"],
            json!(["active", "stopped"])
        );
        assert_required(&schemas["CreateTurn"], &["text"]);
        assert_required(&schemas["CreatedTurn"], &["turn_id", "reply", "audio_url"]);

        let session_transcript = &schemas["SessionTranscript"];
        assert_required(
            session_transcript,
            &[
                "session_id",
                "status",
                "final_job_id",
                "transcript",
                "transcripts",
                "provisional",
            ],
        );
        assert_eq!(
            session_transcript["properties"]["transcripts"]["items"]["$ref"],
            "#/components/schemas/SessionTranscriptEntry"
        );

        assert_required(&schemas["AddedSpeakerSample"], &["id", "audio_id"]);
        assert_eq!(schemas["WebhookEndpointList"]["type"], "array");
        assert_eq!(schemas["WebhookDeliveryList"]["type"], "array");
    }

    #[test]
    fn binary_uploads_streams_and_websockets_are_described_accurately() {
        let doc = public_document();
        for (path, method) in [
            ("/v1/audio", "post"),
            ("/v1/recordings/{recording_id}/chunks", "post"),
            ("/v1/speakers/{speaker_id}/samples", "post"),
        ] {
            let content = &doc["paths"][path][method]["requestBody"]["content"];
            assert_eq!(
                content["application/octet-stream"]["schema"]["format"], "binary",
                "missing binary request body for {method} {path}"
            );
        }
        for (path, method, media, status) in [
            ("/v1/tts/stream", "post", "audio/wav", "202"),
            (
                "/v1/tts/requests/{request_id}/stream",
                "post",
                "audio/wav",
                "202",
            ),
            (
                "/v1/conversations/{conversation_id}/turns/{turn_id}/audio",
                "post",
                "audio/wav",
                "202",
            ),
            (
                "/v1/recordings/{recording_id}/audio",
                "get",
                "application/octet-stream",
                "200",
            ),
            (
                "/v1/models/{model_id}/files/{file_name}",
                "get",
                "application/octet-stream",
                "200",
            ),
        ] {
            let responses = &doc["paths"][path][method]["responses"];
            assert!(
                responses[status]["content"][media]["schema"]["format"] == "binary",
                "missing binary response for {method} {path}"
            );
            assert!(
                !doc["paths"][path][method]["parameters"]
                    .as_array()
                    .is_some_and(|parameters| parameters
                        .iter()
                        .any(|parameter| parameter["name"] == "Idempotency-Key")),
                "streaming or non-idempotent operation advertised Idempotency-Key: {method} {path}"
            );
        }
        for (path, method) in [
            ("/v1/sessions/{session_id}/stream", "get"),
            ("/v1/recordings/{recording_id}/stream", "get"),
            ("/v1/recordings/{recording_id}/events/stream", "get"),
            ("/v1/conversations/{conversation_id}/stream", "get"),
        ] {
            let operation = &doc["paths"][path][method];
            assert_eq!(
                operation["x-websocket"], true,
                "missing websocket marker for {method} {path}"
            );
            assert!(operation["responses"]["101"].is_object());
        }
    }

    #[test]
    fn webhook_status_codes_and_idempotency_headers_match_handlers() {
        let doc = public_document();
        let status = |path: &str, method: &str| {
            doc["paths"][path][method]["responses"]
                .as_object()
                .unwrap()
                .keys()
                .find(|key| key.starts_with('2'))
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(status("/v1/webhook-endpoints", "post"), "201");
        assert_eq!(
            status("/v1/webhook-endpoints/{endpoint_id}/verify", "post"),
            "202"
        );
        assert_eq!(
            status("/v1/webhook-deliveries/{delivery_id}/redeliver", "post"),
            "202"
        );
        let idempotent = |path: &str, method: &str| {
            doc["paths"][path][method]["parameters"]
                .as_array()
                .is_some_and(|parameters| {
                    parameters
                        .iter()
                        .any(|parameter| parameter["name"] == "Idempotency-Key")
                })
        };
        for (path, method) in [
            ("/v1/webhook-endpoints", "post"),
            ("/v1/webhook-endpoints/{endpoint_id}/verify", "post"),
            ("/v1/webhook-endpoints/{endpoint_id}/rotate-secret", "post"),
            ("/v1/webhook-deliveries/{delivery_id}/redeliver", "post"),
            ("/v1/live-tickets", "post"),
            ("/v1/tts/stream", "post"),
            ("/v1/recordings/{recording_id}/finalize", "post"),
            ("/v1/audio", "post"),
        ] {
            let expected = !matches!(
                (path, method),
                ("/v1/tts/stream", "post")
                    | ("/v1/recordings/{recording_id}/finalize", "post")
                    | ("/v1/audio", "post")
            );
            assert_eq!(
                idempotent(path, method),
                expected,
                "wrong idempotency header for {method} {path}"
            );
        }
    }
}
