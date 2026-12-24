use axum::Json;
use axum::extract::State;
use serde_json::{Value, json};

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller};

type OperationSpec<'a> = (
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
);

#[allow(clippy::too_many_arguments)]
fn operation(
    paths: &mut Value,
    path: &str,
    method: &str,
    id: &str,
    summary: &str,
    tag: &str,
    request: Option<&str>,
    response: Option<&str>,
) {
    let mut op = json!({
        "operationId": id,
        "summary": summary,
        "tags": [tag],
        "responses": {
            "200": {"description": "Successful response"},
            "400": {"description": "Invalid request"},
            "401": {"description": "Authentication failed"},
            "403": {"description": "Permission denied"}
        }
    });
    if let Some(schema) = request {
        op["requestBody"] = json!({
            "required": true,
            "content": {"application/json": {"schema": {"$ref": schema}}}
        });
    }
    if let Some(schema) = response {
        op["responses"]["200"] = json!({
            "description": "Successful response",
            "content": {"application/json": {"schema": {"$ref": schema}}}
        });
    }
    let mut parameters = Vec::new();
    let mut rest = path;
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
    if request.is_some() && method != "get" {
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
    paths[path][method] = op;
}

fn document(operations: &[OperationSpec<'_>]) -> Value {
    let mut paths = json!({});
    for (path, method, id, summary, tag, request, response) in operations {
        operation(
            &mut paths, path, method, id, summary, tag, *request, *response,
        );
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
                        "CreateJob": {
                            "type": "object",
                            "required": ["audio_id"],
                            "properties": {
                                "audio_id": {"type": "string", "format": "uuid"},
                                "policy": {"type": "object", "additionalProperties": true},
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
                            "properties": {
                                "url": {"type": "string", "format": "uri"},
                                "event_types": {"type": "array", "items": {"type": "string"}}
                            }
                        },
                        "CreatedWebhookEndpoint": {
                            "type": "object",
                            "required": ["id", "url", "event_types", "status", "secret"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "url": {"type": "string", "format": "uri"},
                                "event_types": {"type": "array", "items": {"type": "string"}},
                                "status": {"type": "string", "enum": ["pending", "active", "disabled"]},
                                "secret": {"type": "string"}
                            }
                        },
                        "CreateSession": {
                            "type": "object",
                            "properties": {
                                "destination": {"type": "string"},
                                "draft_mode": {"type": "string", "enum": ["server", "client"]},
                                "media_type": {"type": "string"},
                                "policy": {"type": "object", "additionalProperties": true}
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
                            "required": ["id", "destination", "draft_mode", "status", "final_job_id"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "destination": {"type": "string"},
                                "draft_mode": {"type": "string"},
                                "status": {"type": "string", "enum": ["open", "closed"]},
                                "final_job_id": {"type": ["string", "null"], "format": "uuid"}
                            }
                        },
                        "CreateSpeaker": {
                            "type": "object",
                            "required": ["external_id"],
                            "properties": {
                                "external_id": {"type": "string"},
                                "display_name": {"type": ["string", "null"]}
                            }
                        },
                        "CreatedSpeaker": {
                            "type": "object",
                            "required": ["id", "external_id"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "external_id": {"type": "string"}
                            }
                        },
                        "Speaker": {
                            "type": "object",
                            "required": ["id", "external_id", "display_name", "samples"],
                            "properties": {
                                "id": {"type": "string", "format": "uuid"},
                                "external_id": {"type": "string"},
                                "display_name": {"type": ["string", "null"]},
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
                            "properties": {
                                "destination": {"type": "string"},
                                "media_type": {"type": "string"},
                                "policy": {"type": "object", "additionalProperties": true},
                                "voice": {"type": "string"},
                                "language": {"type": "string"},
                                "wake_phrases": {"type": "array", "items": {"type": "string"}},
                                "end_of_thought_silence_ms": {"type": "integer"},
                                "wake_phrase_tolerance": {"type": "number"},
                                "wake_backend": {"type": "string"}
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
                                "stop_url": {"type": "string"}
                            }
                        }
    });
    let extra = [
        json!({
                            "WebhookEndpoint": {
                                "type": "object",
                                "required": ["id", "url", "event_types", "status"],
                                "properties": {
                                    "id": {"type": "string", "format": "uuid"},
                                    "url": {"type": "string", "format": "uri"},
                                    "event_types": {"type": "array", "items": {"type": "string"}},
                                    "status": {"type": "string", "enum": ["pending", "active", "disabled"]}
                                }
                            },
                            "WebhookDelivery": {
                                "type": "object",
                                "required": ["id", "event_id", "event_type", "endpoint_id", "status", "attempts"],
                                "properties": {
                                    "id": {"type": "string", "format": "uuid"},
                                    "event_id": {"type": "string", "format": "uuid"},
                                    "event_type": {"type": "string"},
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
                                "required": ["start_ms", "end_ms", "text", "confidence"],
                                "properties": {
                                    "start_ms": {"type": "integer"},
                                    "end_ms": {"type": "integer"},
                                    "text": {"type": "string"},
                                    "confidence": {"type": ["number", "null"]}
                                }
                            },
                            "TranscriptUtterance": {
                                "type": "object",
                                "required": ["id", "start_ms", "end_ms", "text", "speaker", "words"],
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
                                    }
                                }
                            },
                            "Transcript": {
                                "type": "object",
                                "required": ["status", "language", "utterances"],
                                "properties": {
                                    "status": {"type": "string", "enum": ["provisional", "final", "superseded"]},
                                    "language": {"type": ["string", "null"]},
                                    "utterances": {
                                        "type": "array",
                                        "items": {"$ref": "#/components/schemas/TranscriptUtterance"}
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
                                "required": ["source"],
                                "properties": {
                                    "source": {"type": "string", "enum": ["live", "upload"]},
                                    "title": {"type": ["string", "null"]},
                                    "destination": {"type": "string"},
                                    "media_type": {"type": "string"},
                                    "policy": {"type": "object", "additionalProperties": true},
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
                                    "policy": {"type": "object", "additionalProperties": true},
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
                                    "policy": {"type": "object", "additionalProperties": true},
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
                                "properties": {
                                    "policy": {"type": "object", "additionalProperties": true}
                                }
                            },
                            "FinalizeRecording": {
                                "type": "object",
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
                                "type": "object",
                                "required": ["resource_kind", "resource_id", "operation"],
                                "properties": {
                                    "resource_kind": {"type": "string", "enum": ["recording"]},
                                    "resource_id": {"type": "string", "format": "uuid"},
                                    "operation": {"type": "string", "enum": ["stream"]}
                                }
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
                                "required": ["text"],
                                "properties": {
                                    "text": {"type": "string", "minLength": 1}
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
    ];
    for chunk in extra {
        if let (Some(target), Some(source)) = (schemas.as_object_mut(), chunk.as_object()) {
            target.extend(source.clone());
        }
    }
    schemas
}

pub fn public_document() -> Value {
    document(&[
        (
            "/health",
            "get",
            "health",
            "Check server health",
            "system",
            None,
            None,
        ),
        (
            "/v1/models",
            "get",
            "listModels",
            "List model downloads",
            "models",
            None,
            None,
        ),
        (
            "/v1/models/{model_id}/files/{file_name}",
            "get",
            "getModelFile",
            "Download a model file",
            "models",
            None,
            None,
        ),
        (
            "/v1/audio",
            "post",
            "uploadAudio",
            "Upload complete audio",
            "audio",
            None,
            None,
        ),
        (
            "/v1/jobs",
            "post",
            "createJob",
            "Create a transcription job",
            "jobs",
            Some("#/components/schemas/CreateJob"),
            Some("#/components/schemas/CreatedJob"),
        ),
        (
            "/v1/jobs/{job_id}",
            "get",
            "getJob",
            "Get a job",
            "jobs",
            None,
            Some("#/components/schemas/Job"),
        ),
        (
            "/v1/sessions",
            "post",
            "createSession",
            "Create a live session",
            "sessions",
            Some("#/components/schemas/CreateSession"),
            Some("#/components/schemas/CreatedSession"),
        ),
        (
            "/v1/sessions/{session_id}",
            "get",
            "getSession",
            "Get a session",
            "sessions",
            None,
            Some("#/components/schemas/Session"),
        ),
        (
            "/v1/sessions/{session_id}/stream",
            "get",
            "attachSessionStream",
            "Attach the session WebSocket",
            "sessions",
            None,
            None,
        ),
        (
            "/v1/sessions/{session_id}/transcript",
            "get",
            "getSessionTranscript",
            "Get a session transcript",
            "sessions",
            None,
            Some("#/components/schemas/SessionTranscript"),
        ),
        (
            "/v1/recordings",
            "get",
            "listRecordings",
            "List recordings",
            "recordings",
            None,
            Some("#/components/schemas/RecordingPage"),
        ),
        (
            "/v1/recordings",
            "post",
            "createRecording",
            "Create a recording",
            "recordings",
            Some("#/components/schemas/CreateRecording"),
            Some("#/components/schemas/CreatedRecording"),
        ),
        (
            "/v1/recordings/{recording_id}",
            "get",
            "getRecording",
            "Get a recording",
            "recordings",
            None,
            Some("#/components/schemas/Recording"),
        ),
        (
            "/v1/recordings/{recording_id}",
            "delete",
            "deleteRecording",
            "Delete a recording",
            "recordings",
            None,
            None,
        ),
        (
            "/v1/recordings/{recording_id}/transcript",
            "get",
            "getRecordingTranscript",
            "Get a canonical transcript",
            "transcripts",
            None,
            Some("#/components/schemas/RecordingTranscript"),
        ),
        (
            "/v1/recordings/{recording_id}/transcript/revisions",
            "get",
            "listTranscriptRevisions",
            "List final transcript revisions",
            "transcripts",
            None,
            Some("#/components/schemas/TranscriptRevisions"),
        ),
        (
            "/v1/recordings/{recording_id}/audio",
            "get",
            "getRecordingAudio",
            "Read or download recording audio",
            "recordings",
            None,
            None,
        ),
        (
            "/v1/recordings/{recording_id}/transcriptions",
            "post",
            "retranscribeRecording",
            "Request another transcription",
            "transcripts",
            Some("#/components/schemas/RetryRecordingTranscription"),
            Some("#/components/schemas/JobIds"),
        ),
        (
            "/v1/recordings/{recording_id}/events",
            "get",
            "listRecordingEvents",
            "List recording events",
            "recordings",
            None,
            Some("#/components/schemas/RecordingEvents"),
        ),
        (
            "/v1/recordings/{recording_id}/events/stream",
            "get",
            "streamRecordingEvents",
            "Stream recording events over WebSocket",
            "recordings",
            None,
            None,
        ),
        (
            "/v1/recordings/{recording_id}/stream",
            "get",
            "streamRecordingInput",
            "Stream recording input over WebSocket",
            "recordings",
            None,
            None,
        ),
        (
            "/v1/recordings/{recording_id}/chunks",
            "post",
            "uploadRecordingChunk",
            "Upload a framed audio chunk",
            "recordings",
            None,
            Some("#/components/schemas/ChunkAck"),
        ),
        (
            "/v1/recordings/{recording_id}/finalize",
            "post",
            "finalizeRecording",
            "Finalize a recording",
            "recordings",
            Some("#/components/schemas/FinalizeRecording"),
            Some("#/components/schemas/JobIds"),
        ),
        (
            "/v1/recordings/{recording_id}/grants",
            "post",
            "createRecordingGrant",
            "Create a resource grant",
            "grants",
            Some("#/components/schemas/NewGrant"),
            Some("#/components/schemas/CreatedGrant"),
        ),
        (
            "/v1/grants/{grant_id}",
            "delete",
            "revokeGrant",
            "Revoke a resource grant",
            "grants",
            None,
            Some("#/components/schemas/RevokedGrant"),
        ),
        (
            "/v1/live-tickets",
            "post",
            "createLiveTicket",
            "Create a single-use WebSocket ticket",
            "grants",
            Some("#/components/schemas/CreateLiveTicket"),
            Some("#/components/schemas/LiveTicket"),
        ),
        (
            "/v1/speakers",
            "post",
            "createSpeaker",
            "Create a speaker",
            "speakers",
            Some("#/components/schemas/CreateSpeaker"),
            Some("#/components/schemas/CreatedSpeaker"),
        ),
        (
            "/v1/speakers/{speaker_id}",
            "get",
            "getSpeaker",
            "Get a speaker",
            "speakers",
            None,
            Some("#/components/schemas/Speaker"),
        ),
        (
            "/v1/speakers/{speaker_id}",
            "delete",
            "deleteSpeaker",
            "Delete a speaker",
            "speakers",
            None,
            None,
        ),
        (
            "/v1/speakers/{speaker_id}/samples",
            "post",
            "addSpeakerSample",
            "Add a speaker sample",
            "speakers",
            None,
            Some("#/components/schemas/AddedSpeakerSample"),
        ),
        (
            "/v1/speakers/{speaker_id}/samples/{sample_id}",
            "delete",
            "deleteSpeakerSample",
            "Delete a speaker sample",
            "speakers",
            None,
            None,
        ),
        (
            "/v1/tts/stream",
            "post",
            "streamTts",
            "Synthesize speech",
            "tts",
            Some("#/components/schemas/TtsRequest"),
            None,
        ),
        (
            "/v1/tts/stream/{request_id}/cancel",
            "post",
            "cancelTts",
            "Cancel synthesis",
            "tts",
            None,
            None,
        ),
        (
            "/v1/conversations",
            "post",
            "createConversation",
            "Create a conversation",
            "conversations",
            Some("#/components/schemas/CreateConversation"),
            Some("#/components/schemas/CreatedConversation"),
        ),
        (
            "/v1/conversations/{conversation_id}",
            "get",
            "getConversation",
            "Get a conversation",
            "conversations",
            None,
            Some("#/components/schemas/Conversation"),
        ),
        (
            "/v1/conversations/{conversation_id}/stop",
            "post",
            "stopConversation",
            "Stop a conversation",
            "conversations",
            None,
            None,
        ),
        (
            "/v1/conversations/{conversation_id}/stream",
            "get",
            "attachConversationStream",
            "Attach the conversation WebSocket",
            "conversations",
            None,
            None,
        ),
        (
            "/v1/conversations/{conversation_id}/turns",
            "post",
            "createTurn",
            "Create a conversation turn",
            "conversations",
            Some("#/components/schemas/CreateTurn"),
            Some("#/components/schemas/CreatedTurn"),
        ),
        (
            "/v1/conversations/{conversation_id}/turns/{turn_id}/audio",
            "post",
            "uploadTurnAudio",
            "Upload turn audio",
            "conversations",
            None,
            None,
        ),
        (
            "/v1/webhook-endpoints",
            "get",
            "listWebhookEndpoints",
            "List webhook destinations",
            "webhooks",
            None,
            Some("#/components/schemas/WebhookEndpointList"),
        ),
        (
            "/v1/webhook-endpoints",
            "post",
            "createWebhookEndpoint",
            "Create a webhook destination",
            "webhooks",
            Some("#/components/schemas/CreateWebhookEndpoint"),
            Some("#/components/schemas/CreatedWebhookEndpoint"),
        ),
        (
            "/v1/webhook-endpoints/{endpoint_id}",
            "delete",
            "deleteWebhookEndpoint",
            "Delete a webhook destination",
            "webhooks",
            None,
            None,
        ),
        (
            "/v1/webhook-endpoints/{endpoint_id}/verify",
            "post",
            "verifyWebhookEndpoint",
            "Send an endpoint verification challenge",
            "webhooks",
            None,
            None,
        ),
        (
            "/v1/webhook-endpoints/{endpoint_id}/rotate-secret",
            "post",
            "rotateWebhookSecret",
            "Rotate a destination signing secret",
            "webhooks",
            None,
            None,
        ),
        (
            "/v1/webhook-deliveries",
            "get",
            "listWebhookDeliveries",
            "List recent webhook deliveries",
            "webhooks",
            None,
            Some("#/components/schemas/WebhookDeliveryList"),
        ),
        (
            "/v1/webhook-deliveries/{delivery_id}/redeliver",
            "post",
            "redeliverWebhook",
            "Create a fresh delivery for an event",
            "webhooks",
            None,
            None,
        ),
    ])
}

pub fn admin_document() -> Value {
    document(&[
        (
            "/v1/admin/tenants",
            "post",
            "createTenant",
            "Create a tenant",
            "admin",
            None,
            None,
        ),
        (
            "/v1/admin/apps",
            "post",
            "createApp",
            "Create an app",
            "admin",
            None,
            None,
        ),
        (
            "/v1/admin/apps/{app_id}/keys",
            "post",
            "createAppKey",
            "Create an app API key",
            "admin",
            None,
            None,
        ),
        (
            "/v1/admin/keys/{key_id}",
            "delete",
            "revokeKey",
            "Revoke an API key",
            "admin",
            None,
            None,
        ),
        (
            "/v1/admin/apps/{app_id}/destinations",
            "post",
            "allowDestination",
            "Allow an audio destination",
            "admin",
            None,
            None,
        ),
        (
            "/v1/admin/oidc-identities",
            "post",
            "bindOidcIdentity",
            "Bind an OIDC identity",
            "admin",
            None,
            None,
        ),
        (
            "/v1/admin/worker-keys",
            "post",
            "createWorkerKey",
            "Create a worker credential",
            "admin",
            None,
            None,
        ),
        (
            "/v1/admin/quotas",
            "post",
            "setQuota",
            "Set a quota policy",
            "admin",
            None,
            None,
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

    fn response_ref<'a>(doc: &'a Value, path: &str, method: &str) -> &'a str {
        doc["paths"][path][method]["responses"]["200"]["content"]["application/json"]["schema"]
            ["$ref"]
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
                "/v1/recordings/{recording_id}/chunks",
                "post",
                None,
                Some("ChunkAck"),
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
                "/v1/speakers/{speaker_id}/samples",
                "post",
                None,
                Some("AddedSpeakerSample"),
            ),
            ("/v1/tts/stream", "post", Some("TtsRequest"), None),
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
                        doc["paths"][path][method]["responses"]["200"]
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
        assert_required(transcript, &["status", "language", "utterances"]);
        assert_eq!(
            transcript["properties"]["utterances"]["items"]["$ref"],
            "#/components/schemas/TranscriptUtterance"
        );
        let utterance = &schemas["TranscriptUtterance"];
        assert_required(
            utterance,
            &["id", "start_ms", "end_ms", "text", "speaker", "words"],
        );
        assert_eq!(
            utterance["properties"]["words"]["items"]["$ref"],
            "#/components/schemas/TranscriptWord"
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
        assert_required(ticket, &["resource_kind", "resource_id", "operation"]);
        assert_eq!(
            ticket["properties"]["resource_kind"]["enum"],
            json!(["recording"])
        );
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
}
