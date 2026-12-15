//! `zh secret list|get|exec|set|delete`: the secrets of this terminal in
//! OpenBao.
//!
//! In a zeughaus terminal the shim names its documents
//! (`ZEUGHAUS_SECRET_DOCUMENTS`) and the file of a token that reads only
//! them (`ZEUGHAUS_BAO_TOKEN_FILE`); reads use that token. Elsewhere the
//! documents are a work shell's of the checkout at the working directory, or
//! a pane's, read as the user through the AppRole files `get-secret` uses.
//! Writes always act as the user: a terminal's token only reads. The first
//! document that holds a name wins.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use serde_json::{Map, Value, json};
use weida_openbao::{Auth, Config, Error, OpenBao, Secret};
use zeughaus_link::daemon::SecretDocs;
use zeughaus_link::enlist::secret_line;
use zeughaus_link::normalize_origin;
use zeughaus_link::secrets::{
    DOCUMENTS_ENV, ERROR_ENV, MOUNT, TOKEN_FILE_ENV, addr, approle_files, documents,
    documents_from_env,
};

use crate::cli::SecretCommand;
use crate::exit::{self, Answer, Failure};

/// Per request to OpenBao.
const TIMEOUT: Duration = Duration::from_secs(10);

/// `zh secret ...`. `exec` replaces this process with the command, or ends
/// with its exit code.
pub fn run(command: SecretCommand, json: bool) -> ExitCode {
    let answered = match command {
        SecretCommand::Exec { .. } if json => {
            Err(Failure::usage("--json is not available for secret exec"))
        }
        SecretCommand::Exec {
            all,
            names,
            command,
        } => return exec(all, &names, &command).unwrap_or_else(|f| exit::report(&f)),
        SecretCommand::List => list(),
        SecretCommand::Get { name, document } => get(&name, document.as_deref()),
        SecretCommand::Set { name, document } => set(&name, document.as_deref()),
        SecretCommand::Delete { name, document } => delete(&name, document.as_deref()),
    };
    match answered {
        Ok(answer) => answer.print(json),
        Err(failure) => exit::report(&failure),
    }
}

/// Whether `text` can name an environment variable: `[A-Za-z_][A-Za-z0-9_]*`.
pub(crate) fn is_env_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `NAME=VAR` as the secret and the variable it is set as; `NAME` alone is
/// set under its own name.
pub(crate) fn split_binding(text: &str) -> (&str, &str) {
    text.split_once('=').unwrap_or((text, text))
}

/// What this command reads.
struct Scope {
    documents: Vec<String>,
    addr: String,
    /// In a zeughaus terminal: its token, or why it has none. Outside one,
    /// reads act as the user.
    terminal: Option<Result<Secret, Failure>>,
}

fn var(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

fn scope() -> Scope {
    let addr = addr(var);
    if let Some(listed) = var(DOCUMENTS_ENV) {
        return Scope {
            documents: documents_from_env(&listed),
            addr,
            terminal: Some(terminal_token()),
        };
    }
    let docs = std::env::current_dir()
        .map_err(|e| e.to_string())
        .and_then(|dir| crate::ci::repo::checkout(&dir))
        .map_or(SecretDocs::Pane, |checkout| {
            SecretDocs::Work(normalize_origin(&checkout.origin))
        });
    Scope {
        documents: documents(&docs),
        addr,
        terminal: None,
    }
}

/// The token the shim left this terminal.
fn terminal_token() -> Result<Secret, Failure> {
    if let Some(error) = var(ERROR_ENV) {
        return Err(
            Failure::no_answer(format!("this terminal got no OpenBao token: {error}"))
                .with_hint("open a new terminal once OpenBao is reachable"),
        );
    }
    let missing = |detail: String| {
        Failure::no_answer(format!("this terminal has no OpenBao token file: {detail}"))
    };
    let file = var(TOKEN_FILE_ENV)
        .filter(|file| !file.is_empty())
        .ok_or_else(|| missing(format!("{TOKEN_FILE_ENV} is not set")))?;
    let token = std::fs::read_to_string(&file).map_err(|e| missing(format!("{file}: {e}")))?;
    Ok(Secret::new(token.trim()))
}

/// The user's own login: the AppRole `workstation` files.
fn user_auth() -> Result<Auth, Failure> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let no_credentials = |what: &str| {
        Failure::no_answer(format!("no OpenBao credentials of this user: {what}"))
            .with_hint("the infra skill says how a machine gets its role_id and secret_id")
    };
    let (role_file, secret_file) = approle_files(var, home.as_deref().map(Path::new))
        .ok_or_else(|| no_credentials("neither HOME nor BAO_CONFIG_DIR is set"))?;
    let read = |path: &PathBuf| {
        std::fs::read_to_string(path)
            .map(|text| text.trim().to_owned())
            .map_err(|_| no_credentials(&path.display().to_string()))
    };
    Ok(Auth::approle(
        read(&role_file)?,
        Secret::new(read(&secret_file)?),
    ))
}

/// Runs `work` against OpenBao at `addr`, logged in with `auth`.
fn with_bao<T>(
    addr: &str,
    auth: Auth,
    terminal: bool,
    work: impl AsyncFnOnce(&OpenBao) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Failure::failed(format!("cannot start the async runtime: {e}")))?;
    runtime.block_on(async {
        let bao = OpenBao::new(Config {
            allow_insecure: addr.starts_with("http://"),
            timeout: TIMEOUT,
            ..Config::new(addr)
        })
        .map_err(|e| Failure::failed(e.to_string()))?;
        bao.login(auth).await.map_err(|e| match e {
            Error::Api {
                status: 401 | 403, ..
            } if terminal => Failure::no_answer(
                "this terminal's token is no longer valid (revoked, or older than 7 days): open a \
                 new terminal",
            ),
            Error::Api { errors, .. } => {
                Failure::no_answer(format!("OpenBao refused the login: {}", reasons(&errors)))
            }
            e => failure(e, addr, "the login"),
        })?;
        let done = work(&bao).await;
        if !terminal {
            // The user's token is no use past this command.
            let _ = bao.post("auth/token/revoke-self", json!({})).await;
        }
        done
    })
}

/// OpenBao's reasons on one line: they come as a multi-line list.
fn reasons(errors: &[String]) -> String {
    errors
        .iter()
        .flat_map(|e| e.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A request about `what` that failed.
fn failure(e: Error, addr: &str, what: &str) -> Failure {
    match e {
        Error::Api {
            status: 403,
            errors,
        } => Failure::no_answer(format!("OpenBao refused {what}: {}", reasons(&errors))),
        Error::Http(_) | Error::Weida(_) => {
            Failure::no_answer(format!("OpenBao at {addr} does not answer: {e}"))
        }
        e => Failure::failed(format!("{what}: {e}")),
    }
}

/// One document: its fields and its version, 0 for one that does not exist.
struct Document {
    fields: Map<String, Value>,
    version: u64,
}

async fn read(bao: &OpenBao, doc: &str) -> Result<Document, Error> {
    match bao.get(&format!("{MOUNT}/data/{doc}")).await {
        Ok(mut answer) => Ok(Document {
            version: answer
                .pointer("/data/metadata/version")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            fields: match answer.pointer_mut("/data/data") {
                Some(Value::Object(fields)) => std::mem::take(fields),
                _ => Map::new(),
            },
        }),
        Err(Error::Api { status: 404, .. }) => Ok(Document {
            fields: Map::new(),
            version: 0,
        }),
        Err(e) => Err(e),
    }
}

/// `document`, when it is one of `scope`'s; `None` stands for all of them.
fn chosen(scope: &Scope, document: Option<&str>) -> Result<Vec<String>, Failure> {
    match document {
        None => Ok(scope.documents.clone()),
        Some(doc) if scope.documents.iter().any(|d| d == doc) => Ok(vec![doc.to_owned()]),
        Some(doc) => Err(Failure::usage(format!(
            "{doc} is not one of this terminal's documents: {}",
            scope.documents.join(", ")
        ))),
    }
}

/// Each name of `documents` with the document whose value wins and the
/// value. An unreadable document is named on stderr and skipped; when none
/// is readable, the first reason is the failure.
fn read_all(scope: Scope, documents: Vec<String>) -> Result<Winners, Failure> {
    let (auth, terminal) = match scope.terminal {
        Some(token) => (Auth::Token(token?), true),
        None => (user_auth()?, false),
    };
    let addr = scope.addr;
    with_bao(&addr, auth, terminal, async |bao| {
        let mut read_docs = Vec::new();
        let mut first = None;
        for doc in documents {
            match read(bao, &doc).await {
                Ok(document) => read_docs.push((doc, document.fields)),
                Err(e) => {
                    let failure = failure(e, &addr, &doc);
                    eprintln!("note: {doc}: {}", failure.message);
                    first.get_or_insert(failure);
                }
            }
        }
        match first {
            Some(failure) if read_docs.is_empty() => Err(Failure::no_answer(format!(
                "no document is readable: {}",
                failure.message
            ))),
            _ => Ok(winners(&read_docs)),
        }
    })
}

/// Name to its document and value.
type Winners = BTreeMap<String, (String, String)>;

/// The value of each name from the first document that holds it as a string.
fn winners(read: &[(String, Map<String, Value>)]) -> Winners {
    let mut winners = Winners::new();
    for (doc, fields) in read {
        for (name, value) in fields {
            if let Some(value) = value.as_str() {
                winners
                    .entry(name.clone())
                    .or_insert_with(|| (doc.clone(), value.to_owned()));
            }
        }
    }
    winners
}

fn not_in(name: &str, documents: &[String]) -> Failure {
    Failure::not_found(format!("{name} is in none of {}", documents.join(", ")))
}

fn list() -> Result<Answer, Failure> {
    let scope = scope();
    let documents = scope.documents.clone();
    let winners = read_all(scope, documents.clone())?;
    if winners.is_empty() {
        return Err(Failure::not_found(format!(
            "no secret in {}",
            documents.join(", ")
        )));
    }
    let text = winners
        .iter()
        .map(|(name, (doc, _))| format!("{name} {doc}"))
        .collect::<Vec<_>>()
        .join("\n");
    let json = winners
        .iter()
        .map(|(name, (doc, _))| json!({ "name": name, "document": doc }))
        .collect::<Vec<_>>();
    Ok(Answer::new(text, Value::Array(json)))
}

fn get(name: &str, document: Option<&str>) -> Result<Answer, Failure> {
    let scope = scope();
    let documents = chosen(&scope, document)?;
    let mut winners = read_all(scope, documents.clone())?;
    let (doc, value) = winners
        .remove(name)
        .ok_or_else(|| not_in(name, &documents))?;
    let json = json!({ "name": name, "document": doc, "value": value });
    Ok(Answer::new(value, json).bare())
}

fn exec(all: bool, names: &[String], command: &[String]) -> Result<ExitCode, Failure> {
    let scope = scope();
    let documents = scope.documents.clone();
    let winners = read_all(scope, documents.clone())?;
    let mut env = Vec::new();
    if all {
        env.extend(
            winners
                .iter()
                .filter(|(name, _)| is_env_name(name))
                .map(|(name, (_, value))| (name.as_str(), value.as_str())),
        );
    }
    for binding in names {
        let (name, var) = split_binding(binding);
        let (_, value) = winners.get(name).ok_or_else(|| not_in(name, &documents))?;
        env.push((var, value.as_str()));
    }
    let (program, args) = command
        .split_first()
        .ok_or_else(|| Failure::usage("no command to run"))?;
    let mut child = Command::new(program);
    child.args(args).envs(env);
    run_replacing(child, program)
}

/// Replaces this process with `child`.
#[cfg(unix)]
fn run_replacing(mut child: Command, program: &str) -> Result<ExitCode, Failure> {
    use std::os::unix::process::CommandExt;
    let e = child.exec();
    Err(Failure::failed(format!("cannot run {program}: {e}")))
}

/// Runs `child` and ends with its exit code: Windows has no exec.
#[cfg(not(unix))]
fn run_replacing(mut child: Command, program: &str) -> Result<ExitCode, Failure> {
    let status = child
        .status()
        .map_err(|e| Failure::failed(format!("cannot run {program}: {e}")))?;
    Ok(ExitCode::from(
        status
            .code()
            .and_then(|c| u8::try_from(c).ok())
            .unwrap_or(1),
    ))
}

/// The value `set` stores: stdin with one trailing line end stripped; empty
/// and multi-line values are refused.
fn value_from(text: &str) -> Result<&str, Failure> {
    let value = secret_line(text).ok_or_else(|| {
        Failure::usage("the value spans several lines").with_hint("store it as base64 -w0")
    })?;
    if value.is_empty() {
        return Err(Failure::usage("the value is empty"));
    }
    Ok(value)
}

fn set(name: &str, document: Option<&str>) -> Result<Answer, Failure> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(
            Failure::usage("the value comes from stdin, not a terminal").with_hint(
                "pipe the value: read -rs v && printf %s \"$v\" | zh secret set NAME; unset v",
            ),
        );
    }
    let mut text = String::new();
    stdin
        .lock()
        .read_to_string(&mut text)
        .map_err(|e| Failure::failed(format!("cannot read stdin: {e}")))?;
    let value = value_from(&text)?;
    let (doc, version) = write(name, document, Some(value))?;
    Ok(Answer::new(
        format!("{name} set in {doc} (version {version})"),
        json!({ "name": name, "document": doc, "version": version }),
    ))
}

fn delete(name: &str, document: Option<&str>) -> Result<Answer, Failure> {
    let (doc, version) = write(name, document, None)?;
    Ok(Answer::new(
        format!("{name} deleted from {doc} (version {version})"),
        json!({ "name": name, "document": doc, "version": version }),
    ))
}

/// Sets `name` to `value` in the document, or deletes it with `None`, as
/// the user: the document and its new version.
fn write(
    name: &str,
    document: Option<&str>,
    value: Option<&str>,
) -> Result<(String, u64), Failure> {
    let scope = scope();
    let doc = match document {
        Some(_) => chosen(&scope, document)?.remove(0),
        None => scope
            .documents
            .first()
            .cloned()
            .ok_or_else(|| Failure::usage("this terminal has no secret documents"))?,
    };
    let addr = scope.addr;
    let version = with_bao(&addr, user_auth()?, false, async |bao| {
        let mut retried = false;
        loop {
            let mut current = read(bao, &doc).await.map_err(|e| failure(e, &addr, &doc))?;
            match value {
                Some(value) => {
                    current
                        .fields
                        .insert(name.to_owned(), Value::String(value.to_owned()));
                }
                None if current.fields.remove(name).is_none() => {
                    return Err(Failure::not_found(format!("{name} is not in {doc}")));
                }
                None => {}
            }
            let body = json!({ "options": { "cas": current.version }, "data": current.fields });
            match bao.post(&format!("{MOUNT}/data/{doc}"), body).await {
                Ok(answer) => {
                    return Ok(answer
                        .pointer("/data/version")
                        .and_then(Value::as_u64)
                        .unwrap_or(current.version + 1));
                }
                // Someone else wrote in between: once more from their version.
                Err(Error::Api {
                    status: 400,
                    errors,
                }) if !retried && errors.iter().any(|e| e.contains("check-and-set")) => {
                    retried = true;
                }
                Err(e) => return Err(failure(e, &addr, &doc)),
            }
        }
    })?;
    Ok((doc, version))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::String((*v).to_owned())))
            .collect()
    }

    #[test]
    fn the_first_document_holding_a_name_wins() {
        let mut global = fields(&[("A", "global"), ("C", "global")]);
        global.insert("N".into(), json!(1));
        let read = [
            (
                "project".to_owned(),
                fields(&[("A", "project"), ("B", "project")]),
            ),
            ("global".to_owned(), global),
        ];
        let winners = winners(&read);
        let pick = |name: &str| winners.get(name).map(|(d, v)| (d.as_str(), v.as_str()));
        assert_eq!(pick("A"), Some(("project", "project")));
        assert_eq!(pick("B"), Some(("project", "project")));
        assert_eq!(pick("C"), Some(("global", "global")));
        assert_eq!(pick("N"), None);
        assert_eq!(winners.keys().collect::<Vec<_>>(), ["A", "B", "C"]);
    }

    #[test]
    fn a_binding_sets_a_secret_under_its_own_name_or_another() {
        assert_eq!(split_binding("TOKEN"), ("TOKEN", "TOKEN"));
        assert_eq!(split_binding("TOKEN=NPM_TOKEN"), ("TOKEN", "NPM_TOKEN"));
        assert!(is_env_name("_A1"));
        assert!(!is_env_name("1A"));
        assert!(!is_env_name("A-B"));
        assert!(!is_env_name(""));
    }

    #[test]
    fn a_stored_value_is_one_line() {
        assert_eq!(value_from("abc\n"), Ok("abc"));
        assert_eq!(value_from("abc\r\n"), Ok("abc"));
        assert_eq!(value_from("abc"), Ok("abc"));
        assert_eq!(
            value_from("a\nb").map_err(|f| f.exit),
            Err(exit::Exit::Usage)
        );
        assert_eq!(
            value_from("abc\n\n").map_err(|f| f.exit),
            Err(exit::Exit::Usage)
        );
        assert_eq!(value_from("\n").map_err(|f| f.exit), Err(exit::Exit::Usage));
    }
}
