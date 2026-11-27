use std::{
    io::BufReader,
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use limen_renderer_protocol::{
    PROTOCOL_VERSION, Request, RequestBody, Response, ResponseBody, ResponsePayload, read_response,
    write_request,
};

const CONTEXT_ID: u64 = 7;
const RESOURCE_ID: u64 = 11;
const FENCE_ID: u64 = 13;
const EXPECTED_CRASH_STATUS: i32 = 86;

pub(super) fn smoke(renderer: &Path, verify_crash_isolation: bool) -> Result<()> {
    let started = Instant::now();
    let mut client = RendererClient::spawn(renderer, false, started)?;
    let hello = client.hello()?;
    let ResponsePayload::Hello {
        renderer_version,
        protocol_version,
        process_id,
        renderer_timestamp_ns,
    } = hello
    else {
        bail!("renderer returned an unexpected hello payload: {hello:?}");
    };
    println!(
        "renderer connected: pid={process_id}, version={renderer_version}, protocol={protocol_version}, helper_timestamp_ns={renderer_timestamp_ns}"
    );

    let created = client.exchange(RequestBody::CreateResource {
        context_id: CONTEXT_ID,
        resource_id: RESOURCE_ID,
        size_bytes: 4096,
    })?;
    if !matches!(
        created,
        ResponsePayload::ResourceCreated {
            resource_id: RESOURCE_ID,
            total_resource_bytes: 4096
        }
    ) {
        bail!("renderer returned an unexpected resource response: {created:?}");
    }

    let submit_sent_ns = timestamp_ns(started);
    let completed = client.exchange(RequestBody::Submit {
        context_id: CONTEXT_ID,
        fence_id: FENCE_ID,
        resource_ids: vec![RESOURCE_ID],
    })?;
    let submit_received_ns = timestamp_ns(started);
    let ResponsePayload::FenceComplete {
        fence_id: FENCE_ID,
        started_ns,
        completed_ns,
    } = completed
    else {
        bail!("renderer returned an unexpected fence response: {completed:?}");
    };
    if completed_ns < started_ns {
        bail!("renderer fence completion precedes its start timestamp");
    }
    println!(
        "renderer fence complete: id={FENCE_ID}, helper={}..{} ns, host_round_trip={} ns",
        started_ns,
        completed_ns,
        submit_received_ns.saturating_sub(submit_sent_ns)
    );

    let released = client.exchange(RequestBody::ReleaseResource {
        context_id: CONTEXT_ID,
        resource_id: RESOURCE_ID,
    })?;
    if !matches!(
        released,
        ResponsePayload::ResourceReleased {
            resource_id: RESOURCE_ID,
            total_resource_bytes: 0
        }
    ) {
        bail!("renderer returned an unexpected release response: {released:?}");
    }
    if !matches!(
        client.exchange(RequestBody::Shutdown)?,
        ResponsePayload::ShutdownAccepted
    ) {
        bail!("renderer did not accept clean shutdown");
    }
    client.wait_success()?;
    println!("renderer clean lifecycle passed");

    if verify_crash_isolation {
        verify_expected_crash(renderer, started)?;
        println!("renderer crash isolation passed: helper exited 86 and VMM remained alive");
    }
    Ok(())
}

fn verify_expected_crash(renderer: &Path, started: Instant) -> Result<()> {
    let mut client = RendererClient::spawn(renderer, true, started)?;
    let hello = client.hello()?;
    if !matches!(hello, ResponsePayload::Hello { .. }) {
        bail!("crash-test renderer did not complete its handshake");
    }
    let status = client
        .child
        .wait()
        .context("could not wait for crash-test renderer")?;
    client.waited = true;
    if status.code() != Some(EXPECTED_CRASH_STATUS) {
        bail!("crash-test renderer exited with {status}, expected status {EXPECTED_CRASH_STATUS}");
    }
    Ok(())
}

struct RendererClient {
    child: Child,
    reader: BufReader<ChildStdout>,
    writer: ChildStdin,
    next_id: u64,
    started: Instant,
    waited: bool,
}

impl RendererClient {
    fn spawn(renderer: &Path, crash_after_hello: bool, started: Instant) -> Result<Self> {
        let mut command = Command::new(renderer);
        if crash_after_hello {
            command.arg("--crash-after-hello");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("could not launch renderer {}", renderer.display()))?;
        let writer = child.stdin.take().context("renderer stdin was not piped")?;
        let reader = BufReader::new(
            child
                .stdout
                .take()
                .context("renderer stdout was not piped")?,
        );
        Ok(Self {
            child,
            reader,
            writer,
            next_id: 1,
            started,
            waited: false,
        })
    }

    fn hello(&mut self) -> Result<ResponsePayload> {
        let session_timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock is before the Unix epoch")?
            .as_nanos();
        self.exchange(RequestBody::Hello {
            host_version: env!("CARGO_PKG_VERSION").to_owned(),
            minimum_protocol: PROTOCOL_VERSION,
            maximum_protocol: PROTOCOL_VERSION,
            session_id: format!("{}-{session_timestamp}", std::process::id()),
            host_timestamp_ns: timestamp_ns(self.started),
        })
    }

    fn exchange(&mut self, body: RequestBody) -> Result<ResponsePayload> {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .context("renderer request ID overflow")?;
        write_request(&mut self.writer, &Request { id, body })
            .context("could not send renderer request")?;
        let Response {
            id: response_id,
            body,
        } = read_response(&mut self.reader)
            .context("could not read renderer response")?
            .context("renderer closed stdout before responding")?;
        if response_id != id {
            bail!("renderer response ID {response_id} does not match request {id}");
        }
        match body {
            ResponseBody::Success { payload } => Ok(payload),
            ResponseBody::Error { error } => bail!(
                "renderer error {} (fatal={}): {}",
                error.code,
                error.fatal,
                error.message
            ),
        }
    }

    fn wait_success(&mut self) -> Result<()> {
        let status = self.child.wait().context("could not wait for renderer")?;
        self.waited = true;
        if !status.success() {
            bail!("renderer exited with {status}");
        }
        Ok(())
    }
}

impl Drop for RendererClient {
    fn drop(&mut self) {
        if !self.waited {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn timestamp_ns(started: Instant) -> u64 {
    started.elapsed().as_nanos().try_into().unwrap_or(u64::MAX)
}
