use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use neotales_dotenv::{Document, QuoteStyle};
use neotales_env::Platform;

use crate::error::Error;

/// Merged environment passed to a child.
#[derive(Clone, Debug)]
pub(crate) struct EnvMap {
    pub pairs: Vec<(OsString, OsString)>,
    pub utf8: HashMap<String, String>,
}

impl EnvMap {
    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        if let Some(value) = self.utf8.get(key) {
            return Some(value.as_str());
        }
        // Windows keeps the inherited spelling, usually `Path`, and compares
        // names without regard to ASCII case. An exact miss is still a miss on Unix.
        self.utf8
            .iter()
            .find(|(existing, _)| keys_equal(existing, key))
            .map(|(_, value)| value.as_str())
    }

    fn from_document(document: &Document, passthrough: Vec<(OsString, OsString)>) -> Self {
        let mut pairs = Vec::new();
        let mut utf8 = HashMap::new();
        for key in document.keys() {
            if keys_equal(key, "VAELRUN_DETACHED") {
                continue;
            }
            let Some(value) = document.get(key) else {
                continue;
            };
            pairs.push((OsString::from(key), OsString::from(value)));
            utf8.insert(key.to_string(), value.to_string());
        }
        for (key, value) in passthrough {
            if !pairs.iter().any(|(existing, _)| existing == &key) {
                pairs.push((key, value));
            }
        }
        Self { pairs, utf8 }
    }
}

/// Parent pairs, skipping the detach mark, for resolving the injector.
pub(crate) fn parent_map(parent: &[(OsString, OsString)]) -> EnvMap {
    let mut pairs = Vec::new();
    let mut utf8 = HashMap::new();
    for (key, value) in parent {
        if key.to_str() == Some("VAELRUN_DETACHED") {
            continue;
        }
        pairs.push((key.clone(), value.clone()));
        if let (Some(key), Some(value)) = (key.to_str(), value.to_str()) {
            utf8.insert(key.to_string(), value.to_string());
        }
    }
    EnvMap { pairs, utf8 }
}

/// An injector whose program has already passed the trust resolver.
pub(crate) struct Injector<'a> {
    pub argv: &'a [String],
    pub program: &'a Path,
}

/// Parent, then dotenv, then `-u`, then inline. An injector may replace that map.
///
/// Dotenv values stay literal. Parent values stay as the shell left them. Only
/// command-line assignments are expanded, after the injector returns, against
/// values already inserted. A key only the injector added is not expanded.
///
/// Parent entries that are not UTF-8, or whose key is not a valid dotenv key
/// (for example Windows per-drive keys such as `=D:`), are passed through to
/// the child unchanged instead of failing the run.
pub(crate) fn build_env(
    parent: &[(OsString, OsString)],
    dotenv_files: &[PathBuf],
    unset: &[String],
    inline: &[(String, OsString)],
    cwd: &Path,
    injector: Option<Injector<'_>>,
) -> Result<EnvMap, Error> {
    let mut document = Document::new();
    let mut inline_keys: HashSet<String> = HashSet::new();
    // Parent entries kept out of the document (non-UTF-8, or a key that is not
    // a valid dotenv key) and passed through to the child unchanged.
    let mut passthrough = Vec::new();

    for (key, value) in parent {
        if key.to_str() == Some("VAELRUN_DETACHED") {
            continue;
        }
        let (Some(key_str), Some(value_str)) = (key.to_str(), value.to_str()) else {
            passthrough.push((key.clone(), value.clone()));
            continue;
        };
        if put(&mut document, key_str, value_str, None).is_err() {
            passthrough.push((key.clone(), value.clone()));
        }
    }
    for path in dotenv_files {
        let text = fs::read_to_string(path).map_err(|err| Error::io(path, &err))?;
        let parsed = neotales_dotenv::parse(&text);
        reject_invalid(path, &parsed)?;
        for assignment in parsed.assignments() {
            put(
                &mut document,
                assignment.key(),
                assignment.value(),
                Some(assignment.quote()),
            )?;
        }
    }
    for name in unset {
        remove_key(&mut document, name)?;
        inline_keys.retain(|key| !keys_equal(key, name));
    }
    for (key, value) in inline {
        let Some(value) = value.to_str() else {
            continue;
        };
        put(&mut document, key, value, None)?;
        inline_keys.insert(stored_key(&document, key));
    }

    if let Some(injector) = injector {
        let stdout = run_injector(
            injector.program,
            injector.argv,
            &document.to_string(),
            cwd,
            parent,
        )?;
        let parsed = neotales_dotenv::parse(&stdout);
        if let Some(diagnostic) = parsed.first_invalid() {
            let span = diagnostic.span();
            return Err(Error::new(
                1,
                format!(
                    "injector {}:{}: invalid dotenv line",
                    injector.program.display(),
                    span.start_line
                ),
            ));
        }
        document = Document::new();
        for assignment in parsed.assignments() {
            put(
                &mut document,
                assignment.key(),
                assignment.value(),
                Some(assignment.quote()),
            )?;
        }
    }

    let expanded = expand(&document, &inline_keys)?;
    Ok(EnvMap::from_document(&expanded, passthrough))
}

/// Expand command-line assignments against values already inserted.
///
/// `expand_with` is documented to treat an unset name as empty. If it returns
/// an error for that case anyway, the value becomes empty so a missing name
/// does not fail the run.
fn expand(source: &Document, inline_keys: &HashSet<String>) -> Result<Document, Error> {
    let mut out = Document::new();
    for key in source.keys() {
        if keys_equal(key, "VAELRUN_DETACHED") {
            continue;
        }
        let value = source.get(key).unwrap_or("");
        let next = if inline_keys.iter().any(|name| keys_equal(name, key)) {
            expand_inline(value, &out)
        } else {
            value.to_string()
        };
        let quote = quote_of(source, key);
        insert_variable(&mut out, key, &next, quote)?;
    }
    Ok(out)
}

fn expand_inline(value: &str, prior: &Document) -> String {
    neotales_env::expand_with(value, |name| doc_get(prior, name)).unwrap_or_default()
}

fn put(
    document: &mut Document,
    key: &str,
    value: &str,
    quote: Option<QuoteStyle>,
) -> Result<(), Error> {
    let style = quote.unwrap_or_else(|| write_quote(value));
    if document.keys().any(|existing| keys_equal(existing, key)) {
        let stored = stored_key(document, key);
        insert_variable(document, &stored, value, style)
    } else {
        insert_variable(document, key, value, style)
    }
}

/// Insert `key`/`value` under `quote`, falling back to [`QuoteStyle::Double`]
/// when the value cannot be represented under the requested style (for
/// example a parent or expanded value starting with `'`, `"`, or `` ` ``, or
/// containing control characters). `Double` represents any value, so a
/// remaining failure is a key error and is propagated instead of silently
/// dropping the variable. The value itself is never included in the error.
fn insert_variable(
    document: &mut Document,
    key: &str,
    value: &str,
    quote: QuoteStyle,
) -> Result<(), Error> {
    document
        .add_quoted_variable(key, value, quote)
        .or_else(|_| document.add_quoted_variable(key, value, QuoteStyle::Double))
        .map_err(|err| Error::new(1, format!("invalid environment variable `{key}`: {err}")))
}

fn write_quote(value: &str) -> QuoteStyle {
    if value.contains([' ', '#', '\n', '\r', '"', '\'', '`', '\\'])
        || value.starts_with(['\'', '"', '`'])
        || value.trim() != value
        || value.chars().any(|ch| ch < ' ' || ch == '\x7f')
    {
        QuoteStyle::Double
    } else {
        QuoteStyle::Unquoted
    }
}

fn quote_of(document: &Document, key: &str) -> QuoteStyle {
    document
        .assignments()
        .find(|assignment| keys_equal(assignment.key(), key))
        .map(|assignment| assignment.quote())
        .unwrap_or(QuoteStyle::Unquoted)
}

fn remove_key(document: &mut Document, name: &str) -> Result<(), Error> {
    let stored: Vec<String> = document
        .keys()
        .filter(|key| keys_equal(key, name))
        .map(str::to_string)
        .collect();
    if stored.is_empty() {
        return Ok(());
    }
    let mut rebuilt = Document::new();
    for key in document.keys() {
        if stored.iter().any(|gone| keys_equal(gone, key)) {
            continue;
        }
        let value = document.get(key).unwrap_or("");
        insert_variable(&mut rebuilt, key, value, quote_of(document, key))?;
    }
    *document = rebuilt;
    Ok(())
}

fn stored_key(document: &Document, key: &str) -> String {
    document
        .keys()
        .find(|existing| keys_equal(existing, key))
        .unwrap_or(key)
        .to_string()
}

fn doc_get<'a>(document: &'a Document, key: &str) -> Option<&'a str> {
    if let Some(value) = document.get(key) {
        return Some(value);
    }
    document
        .keys()
        .find(|existing| keys_equal(existing, key))
        .and_then(|existing| document.get(existing))
}

pub(crate) fn keys_equal(left: &str, right: &str) -> bool {
    match Platform::host() {
        Platform::Unix => left == right,
        Platform::Windows => left.eq_ignore_ascii_case(right),
        _ => left == right,
    }
}

fn reject_invalid(path: &Path, document: &Document) -> Result<(), Error> {
    if let Some(diagnostic) = document.first_invalid() {
        let span = diagnostic.span();
        return Err(Error::at(path, span.start_line, "invalid dotenv line"));
    }
    Ok(())
}

fn run_injector(
    program: &Path,
    argv: &[String],
    document: &str,
    cwd: &Path,
    parent: &[(OsString, OsString)],
) -> Result<String, Error> {
    let mut cmd = Command::new(program);
    if argv.len() > 1 {
        cmd.args(&argv[1..]);
    }
    cmd.current_dir(cwd);
    cmd.env_clear();
    cmd.envs(parent.iter().cloned());
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::inherit());
    let mut child = cmd.spawn().map_err(|err| Error::io(program, &err))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(document.as_bytes())
            .map_err(|err| Error::io(program, &err))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|err| Error::io(program, &err))?;
    if !output.status.success() {
        let code = output.status.code().unwrap_or(1);
        return Err(Error::new(
            1,
            format!("injector {}: status {code}", program.display()),
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| {
        Error::new(
            1,
            format!("injector {}: stdout is not utf-8", program.display()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_line_names_file_and_line_not_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.env");
        fs::write(&path, "nope\n").unwrap();
        let err = build_env(&[], &[path], &[], &[], dir.path(), None).unwrap_err();
        assert_eq!(err.code, 1);
        assert!(err.message.contains("f.env"));
        assert!(err.message.contains('1'));
        assert!(!err.message.contains("nope"));
    }

    #[test]
    fn dotenv_values_stay_literal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        fs::write(
            &path,
            "BAR=there\nFOO=${BAR}\nKEEP=\"a $b\"\nLIT='${BAR}'\n",
        )
        .unwrap();
        let env = build_env(&[], &[path], &[], &[], dir.path(), None).unwrap();
        assert_eq!(env.get("FOO"), Some("${BAR}"));
        assert_eq!(env.get("KEEP"), Some("a $b"));
        assert_eq!(env.get("LIT"), Some("${BAR}"));
    }

    #[test]
    fn quoted_and_control_values_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let parent: Vec<(OsString, OsString)> = [
            ("SINGLE", "'quoted"),
            ("DOUBLE", "\"quoted"),
            ("BACKTICK", "`quoted"),
            ("TAB", "a\tb"),
            ("LEAD", "'x"),
        ]
        .iter()
        .map(|(key, value)| (OsString::from(*key), OsString::from(*value)))
        .collect();
        let inline = vec![
            ("INLINE_SINGLE".to_string(), OsString::from("'quoted")),
            ("INLINE_DOUBLE".to_string(), OsString::from("\"quoted")),
            ("EXPANDED".to_string(), OsString::from("$LEAD")),
        ];
        let env = build_env(&parent, &[], &[], &inline, dir.path(), None).unwrap();
        assert_eq!(env.get("SINGLE"), Some("'quoted"));
        assert_eq!(env.get("DOUBLE"), Some("\"quoted"));
        assert_eq!(env.get("BACKTICK"), Some("`quoted"));
        assert_eq!(env.get("TAB"), Some("a\tb"));
        assert_eq!(env.get("INLINE_SINGLE"), Some("'quoted"));
        assert_eq!(env.get("INLINE_DOUBLE"), Some("\"quoted"));
        // Expansion can produce a leading quote under an inherited style.
        assert_eq!(env.get("EXPANDED"), Some("'x"));
    }

    #[test]
    fn non_dotenv_parent_keys_pass_through() {
        let dir = tempfile::tempdir().unwrap();
        // Windows per-drive CWD keys (`=D:`) are not valid dotenv keys.
        let parent: Vec<(OsString, OsString)> = [
            (OsString::from("=D:"), OsString::from(r"D:\work")),
            (OsString::from("NORMAL"), OsString::from("ok")),
        ]
        .into_iter()
        .collect();
        let env = build_env(&parent, &[], &[], &[], dir.path(), None).unwrap();
        assert_eq!(env.get("NORMAL"), Some("ok"));
        assert!(
            env.pairs
                .iter()
                .any(|(key, value)| key == "=D:" && value == r"D:\work"),
            "=D: must be preserved in pairs: {:?}",
            env.pairs
        );
    }
}
