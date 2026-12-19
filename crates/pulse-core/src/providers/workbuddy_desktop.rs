// Ported from upstream Providers/Profiled/WorkBuddyDesktop.swift to Windows WBIPC.
use std::{ffi::c_void, fs::OpenOptions, io::Read, os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::{AsRawHandle, FromRawHandle, OwnedHandle}}, path::Path, time::Duration};

use base64::{engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::{io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader}, net::windows::named_pipe::{ClientOptions, NamedPipeClient}, time::{timeout_at, Instant}};
use windows::Win32::{Foundation::{HANDLE, HLOCAL, LocalFree}, Security::{Cryptography::{BCryptHash, BCRYPT_HMAC_SHA256_ALG_HANDLE}, EqualSid, GetTokenInformation, PSID, TokenUser, TOKEN_USER}};

use super::{profile, workbuddy::{ENTERPRISE, FREE, PAID, SUMMARY}};
use crate::{model::Unavailability as Fail, service::FetchContext};

const MAX_FRAME: usize = 1 << 20;
const METHOD: &str = "http.fetch";

// These Win32 entry points are outside the workspace's enabled binding features.
#[link(name = "kernel32")]
extern "system" {
    fn GetNamedPipeServerProcessId(pipe: HANDLE, pid: *mut u32) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> HANDLE;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: HANDLE, access: u32, token: *mut HANDLE) -> i32;
    fn GetSecurityInfo(handle: HANDLE, object_type: i32, information: u32, owner: *mut PSID,
        group: *mut c_void, dacl: *mut c_void, sacl: *mut c_void, descriptor: *mut *mut c_void) -> u32;
}

#[derive(Deserialize)]
struct Discovery { endpoint: String, ticket: String }

pub(super) struct Connection {
    io: BufReader<NamedPipeClient>,
    deadline: Instant,
    channel: String,
    next_id: u64,
}

impl Connection {
    pub(super) async fn open(home: &Path) -> Result<Self, Fail> {
        let bytes = owned_file(&home.join(".workbuddy/wbipc/endpoint.json"), 64 * 1024).ok_or(Fail::LocalAppMissing)?;
        let found: Discovery = profile::decode(&bytes)?;
        if !local_endpoint(&found.endpoint) || found.ticket.trim().is_empty() { return Err(Fail::UnreadableReply); }
        // The named-pipe server may identify the caller but cannot impersonate it.
        let pipe = ClientOptions::new().open(&found.endpoint).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound { Fail::LocalAppMissing } else { Fail::Unreachable }
        })?;
        if !same_user_peer(&pipe) { return Err(Fail::ServerError); }
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut connection = Self { io: BufReader::new(pipe), deadline, channel: String::new(), next_id: 2 };
        timeout_at(deadline, connection.handshake(&found)).await.map_err(|_| Fail::Unreachable)??;
        Ok(connection)
    }

    async fn handshake(&mut self, discovery: &Discovery) -> Result<(), Fail> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| Fail::ServerError)?;
        let nonce = URL_SAFE_NO_PAD.encode(bytes);
        let ticket = discovery.ticket.trim();
        let ticket_id: String = Sha256::digest(ticket).iter().take(8).map(|byte| format!("{byte:02x}")).collect();
        self.send(json!({"type":"session_hello","protocol_min":1,"protocol_max":1,"client_nonce":nonce,
            "ticket_id":ticket_id,"client":{"kind":"external","id":"pulse","version":env!("CARGO_PKG_VERSION")}})).await?;
        let challenge = self.receive().await?;
        if challenge["type"] != "session_challenge" { return Err(Fail::ServerError); }
        let server_nonce = challenge["server_nonce"].as_str().filter(|s| !s.is_empty()).ok_or(Fail::UnreadableReply)?;
        let stated = URL_SAFE_NO_PAD.decode(challenge["server_proof"].as_str().ok_or(Fail::UnreadableReply)?)
            .map_err(|_| Fail::UnreadableReply)?;
        let expected = proof(ticket, "wbipc-s", &discovery.endpoint, &nonce, server_nonce)?;
        if stated.len() != expected.len() || std::hint::black_box(stated.iter().zip(expected).fold(0, |diff, (a, b)| diff | (a ^ b))) != 0 {
            return Err(Fail::ServerError);
        }
        let proof = URL_SAFE_NO_PAD.encode(proof(ticket, "wbipc-c", &discovery.endpoint, &nonce, server_nonce)?);
        self.send(json!({"type":"session_prove","client_proof":proof})).await?;
        if self.receive().await?["type"] != "session_hello_ack" { return Err(Fail::ServerError); }
        self.send(json!({"jsonrpc":"2.0","id":1,"method":"broker/GetPipe","params":{"pipe":"wb.request"}})).await?;
        let pipe = self.result(1).await?;
        if !pipe["methods"].as_array().is_some_and(|methods| methods.iter().any(|method| method == METHOD)) {
            return Err(Fail::LocalLoginMissing);
        }
        self.channel = pipe["channel"].as_str().filter(|s| !s.is_empty()).ok_or(Fail::UnreadableReply)?.to_owned();
        Ok(())
    }

    pub(super) async fn post(&mut self, path: &str, body: Value) -> Result<Vec<u8>, Fail> {
        if !matches!(path, SUMMARY | PAID | FREE | ENTERPRISE) { return Err(Fail::UnreadableReply); }
        timeout_at(self.deadline, async {
            let id = self.next_id;
            self.next_id += 1;
            let body = STANDARD.encode(serde_json::to_vec(&body).map_err(|_| Fail::UnreadableReply)?);
            self.send(json!({"jsonrpc":"2.0","id":id,"method":format!("{}/{METHOD}", self.channel),"mode":"call",
                "params":{"method":"POST","path":path,"headers":{"content-type":"application/json","accept":"application/json"},"body_b64":body}})).await?;
            let result = self.result(id).await?;
            match result["status"].as_u64().ok_or(Fail::UnreadableReply)? {
                200..=299 => STANDARD.decode(result["body_b64"].as_str().ok_or(Fail::UnreadableReply)?).map_err(|_| Fail::UnreadableReply),
                401 | 403 => Err(Fail::LocalLoginExpired),
                429 => Err(Fail::RateLimited),
                _ => Err(Fail::ServerError),
            }
        }).await.map_err(|_| Fail::Unreachable)?
    }

    async fn send(&mut self, frame: Value) -> Result<(), Fail> {
        let mut line = serde_json::to_vec(&frame).map_err(|_| Fail::UnreadableReply)?;
        line.push(b'\n');
        self.io.get_mut().write_all(&line).await.map_err(|_| Fail::Unreachable)
    }

    async fn receive(&mut self) -> Result<Value, Fail> {
        loop {
            let mut line = Vec::new();
            let length = (&mut self.io).take((MAX_FRAME + 1) as u64).read_until(b'\n', &mut line).await.map_err(|_| Fail::Unreachable)?;
            if length == 0 { return Err(Fail::Unreachable); }
            if length > MAX_FRAME || line.last() != Some(&b'\n') { return Err(Fail::UnreadableReply); }
            if !line.iter().all(u8::is_ascii_whitespace) { return profile::decode(&line); }
        }
    }

    async fn result(&mut self, id: u64) -> Result<Value, Fail> {
        loop {
            let mut frame = self.receive().await?;
            if frame["id"].as_u64() != Some(id) { continue; }
            if !frame["error"].is_null() {
                return Err(if frame["error"]["code"] == "E_NOT_CONNECTED" { Fail::LocalLoginMissing } else { Fail::ServerError });
            }
            return Ok(frame["result"].take());
        }
    }
}

fn proof(ticket: &str, role: &str, endpoint: &str, client: &str, server: &str) -> Result<[u8; 32], Fail> {
    let mut message = Vec::new();
    for part in [role, "1", endpoint, client, server] {
        message.extend_from_slice(&(part.len() as u32).to_be_bytes());
        message.extend_from_slice(part.as_bytes());
    }
    let mut digest = [0; 32];
    // The CNG algorithm pseudo-handle requires no lifetime management.
    let status = unsafe { BCryptHash(BCRYPT_HMAC_SHA256_ALG_HANDLE, Some(ticket.as_bytes()), &message, &mut digest) };
    status.ok().map_err(|_| Fail::ServerError)?;
    Ok(digest)
}

fn local_endpoint(endpoint: &str) -> bool {
    endpoint.strip_prefix(r"\\.\pipe\wbipc-").is_some_and(|name| !name.is_empty() && name.len() <= 128 &&
        name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
}

fn token_user(token: HANDLE, buffer: &mut [usize; 32]) -> Option<PSID> {
    let mut size = 0;
    unsafe {
        GetTokenInformation(token, TokenUser, Some(buffer.as_mut_ptr().cast()), std::mem::size_of_val(buffer) as u32, &mut size).ok()?;
        Some((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

fn same_user_peer(pipe: &NamedPipeClient) -> bool {
    let mut pid = 0;
    let mut token = HANDLE::default();
    unsafe {
        if GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) == 0 { return false; }
        // PROCESS_QUERY_LIMITED_INFORMATION and TOKEN_QUERY are sufficient for comparing user SIDs.
        let process = OpenProcess(0x1000, 0, pid);
        if process.is_invalid() { return false; }
        let process = OwnedHandle::from_raw_handle(process.0);
        if OpenProcessToken(HANDLE(process.as_raw_handle()), 8, &mut token) == 0 { return false; }
        let token = OwnedHandle::from_raw_handle(token.0);
        let (mut ours, mut peer) = ([0; 32], [0; 32]);
        let ours = token_user(HANDLE(-4isize as *mut c_void), &mut ours);
        let peer = token_user(HANDLE(token.as_raw_handle()), &mut peer);
        ours.zip(peer).is_some_and(|(ours, peer)| EqualSid(ours, peer).is_ok())
    }
}

fn owned_file(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let file = OpenOptions::new().read(true).custom_flags(0x0020_0000).open(path).ok()?; // FILE_FLAG_OPEN_REPARSE_POINT
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 || metadata.len() > limit as u64 { return None; }
    let mut owner = PSID::default();
    let mut descriptor = std::ptr::null_mut();
    let mut buffer = [0; 32];
    let user = token_user(HANDLE(-4isize as *mut c_void), &mut buffer)?;
    unsafe {
        // SE_FILE_OBJECT and OWNER_SECURITY_INFORMATION; the descriptor owns the owner SID.
        let status = GetSecurityInfo(HANDLE(file.as_raw_handle()), 1, 1, &mut owner,
            std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut descriptor);
        let owned = status == 0 && !owner.0.is_null() && EqualSid(user, owner).is_ok();
        if !descriptor.is_null() { let _ = LocalFree(HLOCAL(descriptor)); }
        if !owned { return None; }
    }
    let mut data = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut data).ok()?;
    (data.len() <= limit).then_some(data)
}

pub(super) fn is_enterprise(ctx: &FetchContext) -> bool {
    let new = ctx.home.join(".workbuddy/auth");
    let name = "workbuddy-desktop.info";
    let marker = "workbuddy-desktop.info.logged-out";
    let migrated = "workbuddy-desktop.info.migrated";
    let local = if ctx.local_app_data.as_os_str().is_empty() {
        ctx.home.join("AppData/Local")
    } else {
        ctx.local_app_data.clone()
    };
    let old = local.join("CodeBuddyExtension/Data/Public/auth");
    let dir = if [name, marker, migrated].iter().any(|name| new.join(name).exists()) { new } else { old };
    if dir.join(marker).exists() { return false; }
    #[derive(Deserialize)]
    struct Info { account: Option<Account> }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Account { enterprise_id: Option<Value> }
    owned_file(&dir.join(name), 4 << 20).and_then(|bytes| profile::decode::<Info>(&bytes).ok())
        .and_then(|info| info.account?.enterprise_id)
        .is_some_and(|id| id.is_number() || id.as_str().is_some_and(|s| !s.trim().is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

    #[test]
    fn local_pipe_only_and_proofs_match_the_wire_contract() {
        let endpoint = r"\\.\pipe\wbipc-fixture";
        assert!(local_endpoint(endpoint));
        assert!(!local_endpoint(r"\\remote\pipe\wbipc-fixture"));
        assert!(!local_endpoint(r"\\.\pipe\wbipc-fixture\extra"));
        let server = proof("fixture-ticket", "wbipc-s", endpoint, "client", "server").unwrap();
        assert_eq!(URL_SAFE_NO_PAD.encode(server), "EN1e6Tp7mHLrbydUy88_Dl1tFWgae9rOZAUn5auk86Y");
        assert_ne!(server, proof("fixture-ticket", "wbipc-c", endpoint, "client", "server").unwrap());
    }

    #[tokio::test]
    async fn reads_enterprise_usage_through_an_authenticated_loopback_pipe() {
        use windows::Win32::Security::{Authorization::{SetSecurityInfo, SE_FILE_OBJECT}, OWNER_SECURITY_INFORMATION};
        use windows::Win32::Storage::FileSystem::WRITE_OWNER;

        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".workbuddy/wbipc");
        std::fs::create_dir_all(&dir).unwrap();
        let endpoint = format!(r"\\.\pipe\wbipc-pulse-test-{}", uuid::Uuid::new_v4());
        let ticket = "synthetic-test-ticket";
        let path = dir.join("endpoint.json");
        let fixture = json!({"endpoint":endpoint,"ticket":ticket}).to_string();
        std::fs::write(&path, &fixture).unwrap();
        // Elevated runners can create files owned by the Administrators group.
        // Give this temporary endpoint the user ownership required by WorkBuddy.
        if owned_file(&path, 64 * 1024).is_none() {
            let file = OpenOptions::new().access_mode(WRITE_OWNER.0).open(&path).unwrap();
            let mut buffer = [0; 32];
            let user = token_user(HANDLE(-4isize as *mut c_void), &mut buffer).unwrap();
            // SAFETY: both the file and the SID backing buffer outlive this call.
            unsafe {
                SetSecurityInfo(HANDLE(file.as_raw_handle()), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION,
                    user, PSID::default(), None, None).ok().unwrap();
            }
        }
        assert_eq!(owned_file(&path, 64 * 1024).as_deref(), Some(fixture.as_bytes()));
        let server = ServerOptions::new().first_pipe_instance(true).create(&endpoint).unwrap();
        let serve = tokio::spawn(async move {
            server.connect().await.unwrap();
            let mut server = BufReader::new(server);
            let hello = read_frame(&mut server).await;
            assert_eq!(hello["type"], "session_hello");
            let client_nonce = hello["client_nonce"].as_str().unwrap();
            let server_nonce = "test-server-nonce";
            let server_proof = proof(ticket, "wbipc-s", &endpoint, client_nonce, server_nonce).unwrap();
            send_frame(&mut server, json!({"type":"session_challenge","server_nonce":server_nonce,"server_proof":URL_SAFE_NO_PAD.encode(server_proof)})).await;
            let prove = read_frame(&mut server).await;
            assert_eq!(prove["client_proof"], URL_SAFE_NO_PAD.encode(proof(ticket, "wbipc-c", &endpoint, client_nonce, server_nonce).unwrap()));
            send_frame(&mut server, json!({"type":"session_hello_ack"})).await;
            assert_eq!(read_frame(&mut server).await["method"], "broker/GetPipe");
            send_frame(&mut server, json!({"id":1,"result":{"channel":"fixture","methods":["http.fetch"]}})).await;
            let request = read_frame(&mut server).await;
            assert_eq!(request["method"], "fixture/http.fetch");
            assert_eq!(request["params"]["path"], ENTERPRISE);
            send_frame(&mut server, json!({"id":2,"result":{"status":200,"body_b64":STANDARD.encode(b"{}")}})).await;
            let mut closed = String::new();
            let _ = server.read_line(&mut closed).await;
        });
        let mut client = Connection::open(home.path()).await.unwrap();
        assert_eq!(client.post("/arbitrary", json!({})).await, Err(Fail::UnreadableReply));
        assert_eq!(client.post(ENTERPRISE, json!({})).await.unwrap(), b"{}");
        drop(client);
        serve.await.unwrap();
    }

    async fn read_frame(server: &mut BufReader<NamedPipeServer>) -> Value {
        let mut line = String::new();
        server.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn send_frame(server: &mut BufReader<NamedPipeServer>, frame: Value) {
        server.get_mut().write_all(format!("{frame}\n").as_bytes()).await.unwrap();
    }
}
