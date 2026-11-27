use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufReader, BufWriter},
    time::Instant,
};

use anyhow::{Context, Result};
use clap::Parser;
use limen_renderer_protocol::{
    MAX_RESOURCE_BYTES, MAX_SESSION_RESOURCE_BYTES, PROTOCOL_VERSION, RemoteError, Request,
    RequestBody, Response, ResponseBody, ResponsePayload, read_request, write_response,
};

#[derive(Debug, Parser)]
#[command(
    name = "limen-renderer",
    version,
    about = "Crash-isolated native renderer helper for Limen"
)]
struct Cli {
    /// Exit with status 86 after flushing a valid hello response.
    #[arg(long, hide = true)]
    crash_after_hello: bool,
}

#[derive(Debug, Clone, Copy)]
struct Resource {
    owner_context: u64,
    size_bytes: u64,
}

struct RendererSession {
    started: Instant,
    handshake_complete: bool,
    session_id: Option<String>,
    resources: BTreeMap<u64, Resource>,
    fences: BTreeSet<u64>,
    total_resource_bytes: u64,
    shutdown_requested: bool,
}

impl Default for RendererSession {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            handshake_complete: false,
            session_id: None,
            resources: BTreeMap::new(),
            fences: BTreeSet::new(),
            total_resource_bytes: 0,
            shutdown_requested: false,
        }
    }
}

impl RendererSession {
    fn handle(&mut self, request: &Request) -> Response {
        let id = request.id;
        let body = match &request.body {
            RequestBody::Hello {
                minimum_protocol,
                maximum_protocol,
                session_id,
                ..
            } => self.hello(*minimum_protocol, *maximum_protocol, session_id),
            _ if !self.handshake_complete => error(
                "handshake-required",
                "send hello before renderer operations".to_owned(),
                true,
            ),
            RequestBody::CreateResource {
                context_id,
                resource_id,
                size_bytes,
            } => self.create_resource(*context_id, *resource_id, *size_bytes),
            RequestBody::Submit {
                context_id,
                fence_id,
                resource_ids,
            } => self.submit(*context_id, *fence_id, resource_ids),
            RequestBody::ReleaseResource {
                context_id,
                resource_id,
            } => self.release_resource(*context_id, *resource_id),
            RequestBody::Shutdown if !self.resources.is_empty() => error(
                "resources-live",
                format!(
                    "release {} renderer resources before shutdown",
                    self.resources.len()
                ),
                false,
            ),
            RequestBody::Shutdown => {
                self.shutdown_requested = true;
                success(ResponsePayload::ShutdownAccepted)
            }
        };
        Response { id, body }
    }

    fn hello(&mut self, minimum: u16, maximum: u16, session_id: &str) -> ResponseBody {
        if self.handshake_complete {
            return error(
                "duplicate-hello",
                "renderer session is already negotiated".to_owned(),
                true,
            );
        }
        if minimum > maximum || !(minimum..=maximum).contains(&PROTOCOL_VERSION) {
            return error(
                "incompatible-protocol",
                format!(
                    "host accepts renderer protocol {minimum}..={maximum}; helper requires {PROTOCOL_VERSION}"
                ),
                true,
            );
        }
        if session_id.is_empty() || session_id.len() > 128 {
            return error(
                "invalid-session-id",
                "session ID must contain 1..=128 bytes".to_owned(),
                true,
            );
        }
        self.handshake_complete = true;
        self.session_id = Some(session_id.to_owned());
        success(ResponsePayload::Hello {
            renderer_version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol_version: PROTOCOL_VERSION,
            process_id: std::process::id(),
            renderer_timestamp_ns: self.timestamp_ns(),
        })
    }

    fn create_resource(
        &mut self,
        context_id: u64,
        resource_id: u64,
        size_bytes: u64,
    ) -> ResponseBody {
        if resource_id == 0 || context_id == 0 || size_bytes == 0 || size_bytes > MAX_RESOURCE_BYTES
        {
            return error(
                "invalid-resource",
                format!(
                    "context/resource IDs and size must be non-zero; maximum size is {MAX_RESOURCE_BYTES}"
                ),
                false,
            );
        }
        if self.resources.contains_key(&resource_id) {
            return error(
                "resource-exists",
                format!("resource {resource_id} already exists"),
                false,
            );
        }
        let Some(total) = self.total_resource_bytes.checked_add(size_bytes) else {
            return error(
                "resource-limit",
                "resource byte total overflowed".to_owned(),
                true,
            );
        };
        if total > MAX_SESSION_RESOURCE_BYTES {
            return error(
                "resource-limit",
                format!("session resource bytes would exceed {MAX_SESSION_RESOURCE_BYTES}"),
                false,
            );
        }
        self.resources.insert(
            resource_id,
            Resource {
                owner_context: context_id,
                size_bytes,
            },
        );
        self.total_resource_bytes = total;
        success(ResponsePayload::ResourceCreated {
            resource_id,
            total_resource_bytes: total,
        })
    }

    fn submit(&mut self, context_id: u64, fence_id: u64, resource_ids: &[u64]) -> ResponseBody {
        if context_id == 0 || fence_id == 0 || resource_ids.is_empty() {
            return error(
                "invalid-submit",
                "context, fence, and at least one resource are required".to_owned(),
                false,
            );
        }
        if !self.fences.insert(fence_id) {
            return error(
                "fence-exists",
                format!("fence {fence_id} was already submitted"),
                false,
            );
        }
        for resource_id in resource_ids {
            let Some(resource) = self.resources.get(resource_id) else {
                self.fences.remove(&fence_id);
                return error(
                    "unknown-resource",
                    format!("resource {resource_id} does not exist"),
                    false,
                );
            };
            if resource.owner_context != context_id {
                self.fences.remove(&fence_id);
                return error(
                    "wrong-resource-owner",
                    format!(
                        "resource {resource_id} belongs to context {}, not {context_id}",
                        resource.owner_context
                    ),
                    true,
                );
            }
        }
        let started_ns = self.timestamp_ns();
        // No graphics backend is attached at this gate. Completion proves
        // ownership and fence ordering across the process boundary.
        let completed_ns = self.timestamp_ns().max(started_ns);
        success(ResponsePayload::FenceComplete {
            fence_id,
            started_ns,
            completed_ns,
        })
    }

    fn release_resource(&mut self, context_id: u64, resource_id: u64) -> ResponseBody {
        let Some(resource) = self.resources.get(&resource_id).copied() else {
            return error(
                "unknown-resource",
                format!("resource {resource_id} does not exist"),
                false,
            );
        };
        if resource.owner_context != context_id {
            return error(
                "wrong-resource-owner",
                format!(
                    "resource {resource_id} belongs to context {}, not {context_id}",
                    resource.owner_context
                ),
                true,
            );
        }
        self.resources.remove(&resource_id);
        self.total_resource_bytes -= resource.size_bytes;
        success(ResponsePayload::ResourceReleased {
            resource_id,
            total_resource_bytes: self.total_resource_bytes,
        })
    }

    fn timestamp_ns(&self) -> u64 {
        self.started
            .elapsed()
            .as_nanos()
            .try_into()
            .unwrap_or(u64::MAX)
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    let mut session = RendererSession::default();

    while let Some(request) =
        read_request(&mut reader).context("failed to read renderer request")?
    {
        let is_hello = matches!(&request.body, RequestBody::Hello { .. });
        let response = session.handle(&request);
        write_response(&mut writer, &response).context("failed to write renderer response")?;
        if cli.crash_after_hello && is_hello && session.handshake_complete {
            std::process::exit(86);
        }
        if session.shutdown_requested {
            break;
        }
    }
    Ok(())
}

fn success(payload: ResponsePayload) -> ResponseBody {
    ResponseBody::Success { payload }
}

fn error(code: &str, message: String, fatal: bool) -> ResponseBody {
    ResponseBody::Error {
        error: RemoteError {
            code: code.to_owned(),
            message,
            fatal,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: u64, body: RequestBody) -> Request {
        Request { id, body }
    }

    fn hello() -> Request {
        request(
            1,
            RequestBody::Hello {
                host_version: "test".to_owned(),
                minimum_protocol: 1,
                maximum_protocol: 1,
                session_id: "test-session".to_owned(),
                host_timestamp_ns: 0,
            },
        )
    }

    #[test]
    fn enforces_resource_ownership_and_lifetime() {
        let mut session = RendererSession::default();
        assert!(matches!(
            session.handle(&hello()).body,
            ResponseBody::Success {
                payload: ResponsePayload::Hello { .. }
            }
        ));
        let create = request(
            2,
            RequestBody::CreateResource {
                context_id: 7,
                resource_id: 11,
                size_bytes: 4096,
            },
        );
        assert!(matches!(
            session.handle(&create).body,
            ResponseBody::Success {
                payload: ResponsePayload::ResourceCreated { .. }
            }
        ));
        let wrong_owner = request(
            3,
            RequestBody::Submit {
                context_id: 8,
                fence_id: 1,
                resource_ids: vec![11],
            },
        );
        assert!(matches!(
            session.handle(&wrong_owner).body,
            ResponseBody::Error { .. }
        ));
        let release = request(
            4,
            RequestBody::ReleaseResource {
                context_id: 7,
                resource_id: 11,
            },
        );
        assert!(matches!(
            session.handle(&release).body,
            ResponseBody::Success {
                payload: ResponsePayload::ResourceReleased { .. }
            }
        ));
        assert_eq!(session.total_resource_bytes, 0);
    }
}
