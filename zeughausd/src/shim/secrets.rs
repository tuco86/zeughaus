//! The OpenBao token a terminal starts with. The shim logs in as its user,
//! with the AppRole files `get-secret` uses, and mints one token through the
//! role `zeughaus-terminal`: it reads only the terminal's documents
//! (`zeughaus_link::secrets::documents`), lives 7 days at most and is not
//! renewable. The terminal gets it as a 0600 file, and its environment the
//! file's path, the documents and OpenBao's address, never a value: `zh
//! secret` reads with the token. The documents' values are masked in the
//! log all the same. The shim revokes the token and removes its file when
//! the terminal's program ends.
//!
//! A user without credentials, or an OpenBao that does not answer, still
//! gets the terminal; `ZEUGHAUS_SECRET_ERROR` says why it has no token.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use weida_openbao::{Auth, Config, Error, OpenBao, Secret};
use zeughaus_link::daemon::ShimSpec;
use zeughaus_link::secrets::{
    DOCUMENTS_ENV, ERROR_ENV, MOUNT, TERMINAL_ROLE, TERMINAL_TOKEN_TTL, TOKEN_FILE_ENV, addr,
    approle_files, documents, documents_env, policy,
};

/// Per request; the whole mint is held to [`MINT_WAIT`].
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MINT_WAIT: Duration = Duration::from_secs(10);

/// What the terminal starts with: its env additions and the values its log
/// never shows.
pub struct Minted {
    pub env: Vec<(String, String)>,
    pub masks: Vec<String>,
    pub token: Option<TerminalToken>,
}

/// The terminal's token: revoked and its file removed by [`TerminalToken::end`].
pub struct TerminalToken {
    bao: OpenBao,
    file: PathBuf,
}

/// The token of the terminal `spec` starts, when its kind reads documents.
pub async fn mint(spec: &ShimSpec) -> Minted {
    let mut minted = Minted {
        env: Vec::new(),
        masks: Vec::new(),
        token: None,
    };
    let docs = documents(&spec.spawn.secrets);
    let Some(policy) = policy(&spec.spawn.secrets).filter(|_| !docs.is_empty()) else {
        return minted;
    };
    let addr = addr(|key| std::env::var(key).ok());
    minted.env.push(("BAO_ADDR".to_owned(), addr.clone()));
    minted
        .env
        .push((DOCUMENTS_ENV.to_owned(), documents_env(&docs)));
    let issued =
        tokio::time::timeout(MINT_WAIT, issue(spec, &addr, policy, &docs, &mut minted)).await;
    let failure = match issued {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e),
        // The token and its file are in place; only masks are missing.
        Err(_) if minted.token.is_some() => {
            eprintln!(
                "[shim {}] the documents were not all read for masking within {}s",
                spec.terminal,
                MINT_WAIT.as_secs()
            );
            None
        }
        Err(_) => Some(format!(
            "OpenBao at {addr} minted no token within {}s",
            MINT_WAIT.as_secs()
        )),
    };
    if let Some(message) = failure {
        eprintln!("[shim {}] no OpenBao token: {message}", spec.terminal);
        minted.env.push((ERROR_ENV.to_owned(), message));
    }
    minted
}

/// Logs in as the user, mints the terminal's token, writes its file and
/// reads the documents for the masks. Once `minted.token` is set the token
/// file exists and its variable is in `minted.env`, so a caller that stops
/// waiting keeps a working token.
async fn issue(
    spec: &ShimSpec,
    addr: &str,
    policy: &str,
    docs: &[String],
    minted: &mut Minted,
) -> Result<(), String> {
    let home = super::home_dir();
    let (role_file, secret_file) = approle_files(
        |key| std::env::var(key).ok(),
        home.as_deref().map(Path::new),
    )
    .ok_or("no OpenBao credentials: neither HOME nor BAO_CONFIG_DIR is set")?;
    // Before any request: a host without credentials does not wait.
    let read = |path: &Path| {
        std::fs::read_to_string(path)
            .map(|text| text.trim().to_owned())
            .map_err(|e| format!("no OpenBao credentials: {}: {e}", path.display()))
    };
    let role_id = read(&role_file)?;
    let secret_id = Secret::new(read(&secret_file)?);
    let own = client(addr)?;
    own.login(Auth::approle(role_id, secret_id))
        .await
        .map_err(|e| format!("the user's AppRole login at {addr}: {e}"))?;
    let token = new_token(&own, &token_request(spec, policy, docs))
        .await
        .map_err(|e| format!("minting the terminal token: {e}"))?;
    if let Err(e) = own.post("auth/token/revoke-self", json!({})).await {
        eprintln!(
            "[shim {}] workstation token not revoked: {e}",
            spec.terminal
        );
    }
    let bao = client(addr)?;
    bao.login(Auth::Token(Secret::new(token.clone())))
        .await
        .map_err(|e| format!("the terminal token: {e}"))?;
    let file = token_file(spec.terminal, &spec.host);
    if let Err(e) = write_token_file(&file, &token) {
        if let Err(e) = bao.post("auth/token/revoke-self", json!({})).await {
            eprintln!("[shim {}] terminal token not revoked: {e}", spec.terminal);
        }
        return Err(format!("token file {}: {e}", file.display()));
    }
    minted.masks.push(token);
    minted
        .env
        .push((TOKEN_FILE_ENV.to_owned(), file.display().to_string()));
    minted.token = Some(TerminalToken {
        bao: bao.clone(),
        file,
    });
    for doc in docs {
        match bao.get(&format!("{MOUNT}/data/{doc}")).await {
            Ok(answer) => {
                if let Some(Value::Object(fields)) = answer.pointer("/data/data") {
                    minted.masks.extend(
                        fields
                            .values()
                            .filter_map(Value::as_str)
                            .map(|value| value.trim_end_matches(['\r', '\n']).to_owned()),
                    );
                }
            }
            Err(Error::Api { status: 404, .. }) => {}
            Err(e) => eprintln!("[shim {}] {doc} not read for masking: {e}", spec.terminal),
        }
    }
    Ok(())
}

fn client(addr: &str) -> Result<OpenBao, String> {
    OpenBao::new(Config {
        allow_insecure: addr.starts_with("http://"),
        timeout: REQUEST_TIMEOUT,
        ..Config::new(addr)
    })
    .map_err(|e| e.to_string())
}

/// `auth/token/create/<role>` with `own`: the new token.
async fn new_token(own: &OpenBao, request: &Value) -> Result<String, Error> {
    let mut answer = own
        .post(
            &format!("auth/token/create/{TERMINAL_ROLE}"),
            request.clone(),
        )
        .await?;
    match answer.pointer_mut("/auth/client_token") {
        Some(Value::String(token)) => Ok(std::mem::take(token)),
        _ => Err(Error::Shape("OpenBao answered without a token".into())),
    }
}

/// The body of the token request: the policy and lifetime, and metadata
/// that names the terminal in OpenBao's audit log.
fn token_request(spec: &ShimSpec, policy: &str, documents: &[String]) -> Value {
    json!({
        "policies": [policy],
        "ttl": TERMINAL_TOKEN_TTL,
        "display_name": format!("terminal-{}", spec.terminal),
        "meta": {
            "terminal": spec.terminal.to_string(),
            "host": spec.host,
            "user": super::user_name(),
            "kind": super::kind_name(spec.spawn.kind),
            "documents": documents_env(documents),
        },
    })
}

/// Where the token of `terminal` on `host` is kept: the user's runtime
/// directory, else a directory of the user's in the temporary one.
fn token_file(terminal: u64, host: &str) -> PathBuf {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
        Some(runtime) => PathBuf::from(runtime).join("zeughaus-tokens"),
        None => std::env::temp_dir().join(format!("zeughaus-tokens-{}", super::user_name())),
    };
    let host: String = host
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("terminal-{host}-{terminal}"))
}

/// Writes `token` alone into a new file at `path`, readable by the user
/// only.
fn write_token_file(path: &Path, token: &str) -> std::io::Result<()> {
    let mut dir = std::fs::DirBuilder::new();
    dir.recursive(true);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        dir.mode(0o700);
        options.mode(0o600);
    }
    if let Some(parent) = path.parent() {
        dir.create(parent)?;
    }
    let mut file = match options.open(path) {
        // A shim that was killed left it behind.
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            std::fs::remove_file(path)?;
            options.open(path)?
        }
        opened => opened?,
    };
    file.write_all(token.as_bytes())
}

impl TerminalToken {
    /// Revokes the token and removes its file.
    pub async fn end(self) {
        match tokio::time::timeout(
            REQUEST_TIMEOUT,
            self.bao.post("auth/token/revoke-self", json!({})),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => eprintln!("[shim] terminal token not revoked: {e}"),
            Err(_) => eprintln!(
                "[shim] terminal token not revoked: no answer within {}s",
                REQUEST_TIMEOUT.as_secs()
            ),
        }
        match std::fs::remove_file(&self.file) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                eprintln!("[shim] {} not removed: {e}", self.file.display());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use zeughaus_link::ActivityKind;
    use zeughaus_link::daemon::{Placement, SecretDocs, SizePolicy, SpawnRequest};

    use super::*;

    fn spec(kind: ActivityKind, secrets: SecretDocs) -> ShimSpec {
        ShimSpec {
            spawn: SpawnRequest {
                kind,
                label: "t".into(),
                program: "sh".into(),
                args: Vec::new(),
                cwd: None,
                env: Vec::new(),
                cols: 80,
                rows: 24,
                size: SizePolicy::Follow,
                placement: Placement::Detached,
                masks: Vec::new(),
                archive: None,
                secrets,
            },
            log: [0; 16],
            terminal: 7,
            annotations: BTreeMap::new(),
            ci_runner: None,
            host: "tuco-pc".into(),
        }
    }

    #[test]
    fn a_work_shell_asks_for_the_shell_policy_and_names_itself() {
        let secrets = SecretDocs::Work("h/o/r".into());
        let docs = documents(&secrets);
        let request = token_request(
            &spec(ActivityKind::Shell, secrets.clone()),
            policy(&secrets).unwrap(),
            &docs,
        );
        assert_eq!(request["policies"], json!(["zeughaus-read-shell"]));
        assert_eq!(request["ttl"], "168h");
        assert_eq!(request["display_name"], "terminal-7");
        let meta = &request["meta"];
        assert_eq!(meta["terminal"], "7");
        assert_eq!(meta["host"], "tuco-pc");
        assert_eq!(meta["kind"], "shell");
        assert_eq!(meta["documents"], "zeughaus/h/o/r/shell,zeughaus/shell");
        assert!(meta["user"].is_string());
    }

    #[test]
    fn a_session_asks_for_the_omp_policy() {
        let secrets = SecretDocs::Session("h/o/r".into());
        let docs = documents(&secrets);
        let request = token_request(
            &spec(ActivityKind::Session, secrets.clone()),
            policy(&secrets).unwrap(),
            &docs,
        );
        assert_eq!(request["policies"], json!(["zeughaus-read-omp"]));
        assert_eq!(request["meta"]["kind"], "session");
        assert_eq!(
            request["meta"]["documents"],
            "zeughaus/h/o/r/omp,zeughaus/omp"
        );
    }

    #[test]
    fn the_token_file_name_holds_no_character_of_the_host_beyond_a_safe_set() {
        let file = token_file(12, "a b/../c:d.e_f-g");
        assert_eq!(
            file.file_name().and_then(|name| name.to_str()),
            Some("terminal-a_b_.._c_d.e_f-g-12")
        );
    }
}
