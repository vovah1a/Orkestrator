//! Parent-bound delegation. The MCP side receives only the operations below.
//! It cannot select a profile, change permissions, or name a parent attempt.
use super::protocol::error;
use crate::domain::types::AppError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{self, BufRead, BufReader, Write},
    os::unix::net::UnixStream,
};

#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct DelegateRequest {
    pub goal: String,
    pub artifacts: Vec<String>,
}
impl DelegateRequest {
    pub(crate) fn validate(&self, inputs: &BTreeSet<String>) -> Result<(), AppError> {
        if self.goal.trim().is_empty()
            || self.goal.len() > 8192
            || self.artifacts.len() > 64
            || self.artifacts.iter().any(|id| !inputs.contains(id))
        {
            return Err(error("delegate_input", "Запрошены недоступные материалы"));
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(
    tag = "name",
    content = "arguments",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum DelegateCall {
    DelegateStart(DelegateRequest),
    DelegateStatus(DelegateId),
    DelegateResult(DelegateId),
    DelegateCancel(DelegateId),
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DelegateId {
    pub attempt_id: String,
}
fn list() -> Value {
    let id = json!({"type":"object","additionalProperties":false,"properties":{"attemptId":{"type":"string"}},"required":["attemptId"]});
    let start = json!({"type":"object","additionalProperties":false,"properties":{"goal":{"type":"string"},"artifacts":{"type":"array","items":{"type":"string"}}},"required":["goal","artifacts"]});
    json!({"tools":[{"name":"delegate_start","description":"Start an authorized subtask","inputSchema":start},
        {"name":"delegate_status","description":"Read subtask status","inputSchema":id},{"name":"delegate_result","description":"Read committed result","inputSchema":id},{"name":"delegate_cancel","description":"Cancel the subtask","inputSchema":id}]})
}
fn frame(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    let mut line = Vec::new();
    if reader.take(32769).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if line.len() > 32768 || line.last() != Some(&b'\n') {
        return Err(io::Error::other("invalid frame length"));
    }
    Ok(Some(line))
}
fn send(out: &mut impl Write, v: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *out, v)?;
    out.write_all(b"\n")?;
    out.flush()
}
/// The upstream channel is bound to exactly one parent by its creator.
pub fn serve(
    mut input: impl BufRead,
    mut output: impl Write,
    mut upstream: UnixStream,
) -> io::Result<()> {
    let mut replies = BufReader::new(upstream.try_clone()?);
    let mut initialized = false;
    while let Some(line) = frame(&mut input)? {
        let mut req: Value = serde_json::from_slice(&line)?;
        if req["jsonrpc"] != "2.0" {
            return Err(io::Error::other("invalid rpc"));
        }
        if req.get("id").is_none() {
            continue;
        }
        let id = req["id"].take();
        let result = match req["method"].as_str() {
            Some("initialize") => {
                initialized = true;
                Ok(
                    json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"orkestrator","version":"1"}}),
                )
            }
            Some("ping") => Ok(json!({})),
            Some("tools/list") if initialized => Ok(list()),
            Some("tools/call") if initialized => {
                let mut params = req["params"].take();
                // MCP request metadata belongs to the transport, never to the host operation.
                if let Some(object) = params.as_object_mut() {
                    object.remove("_meta");
                }
                match serde_json::from_value::<DelegateCall>(params) {
                    Ok(call) => {
                        send(&mut upstream, &serde_json::to_value(call)?)?;
                        let bytes = frame(&mut replies)?
                            .ok_or_else(|| io::Error::other("parent closed"))?;
                        let response: Value = serde_json::from_slice(&bytes)?;
                        Ok(
                            json!({"isError":response.get("error").is_some(),"content":[{"type":"text","text":response.to_string()}]}),
                        )
                    }
                    Err(_) => Err(-32602),
                }
            }
            _ => Err(-32601),
        };
        let response = match result {
            Ok(v) => json!({"jsonrpc":"2.0","id":id,"result":v}),
            Err(code) => {
                json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":"Unsupported request"}})
            }
        };
        send(&mut output, &response)?;
    }
    Ok(())
}
pub fn run_stdio() -> io::Result<()> {
    let channel = UnixStream::connect("/run/ork/broker.sock")?;
    serve(io::stdin().lock(), io::stdout().lock(), channel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegates_can_only_request_available_artifacts() {
        let request = DelegateRequest {
            goal: "Check material".into(),
            artifacts: vec!["version".into()],
        };
        assert_eq!(
            request.validate(&BTreeSet::new()).unwrap_err().code,
            "delegate_input"
        );
        assert!(
            request
                .validate(&["version".into()].into_iter().collect())
                .is_ok()
        );
    }
}
