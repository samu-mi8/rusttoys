//! Which environment variables hold secrets, so the editor can hide their values.
//!
//! Two independent checks, both pure:
//!
//! - [`is_secret_name`]: the name, split into words (`GITHUB_TOKEN`, `githubToken` and
//!   `GitHub-Token` all give `GITHUB` + `TOKEN`), contains a secret word (`TOKEN`, `SECRET`,
//!   `PASSWORD`, `PWD`, `AUTH`, `CREDENTIALS`...), a secret pair (`API KEY`, `ACCESS KEY`,
//!   `CONNECTION STRING`...) or ends in `KEY`. Names that only describe a secret (`TOKEN_URL`,
//!   `PASSWORD_FILE`, `SSH_AUTH_SOCK`, `AWS_ACCESS_KEY_ID`) and a few known non-secret names
//!   (`PWD`, the current directory in Unix shells) are left alone. Words are matched whole:
//!   `KEYBOARD`, `HOTKEY`, `AUTHOR`, `ASKPASS` and `PWDHELPER` are not secret words.
//! - [`is_secret_value`]: the value looks like a credential whatever its name: a token with
//!   a well-known prefix (`ghp_`, `github_pat_`, `sk-`, `xoxb-`, `AKIA`...), a JWT, a
//!   Telegram bot token, a PEM private key, or a URL with a password (`scheme://user:pw@`).
//!   Deliberately conservative: no guessing from entropy alone.

/// Hides a value of `len` characters: dots and a length hint, never any of its characters.
pub fn masked(value: &str) -> String {
    match value.chars().count() {
        1 => "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022} (1 char)".into(),
        n => format!("\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022} ({n} chars)"),
    }
}

/// Whether a variable's value should be hidden: an empty value has nothing to hide.
pub fn is_secret(name: &str, value: &str) -> bool {
    !value.is_empty() && (is_secret_name(name) || is_secret_value(value))
}

// ---------------------------------------------------------------------------
// Names

/// Whole names that look secret but are not: `PWD` is the working directory in Unix shells
/// (Git Bash, MSYS2, Cygwin export it).
const NOT_SECRET_NAMES: &[&str] = &["PWD", "OLDPWD"];

/// Words that are secret on their own.
const SECRET_WORDS: &[&str] = &[
    "TOKEN",
    "TOKENS",
    "SECRET",
    "SECRETS",
    "PASSWORD",
    "PASSWORDS",
    "PASSWD",
    "PASS",
    "PWD",
    "PASSPHRASE",
    "CREDENTIAL",
    "CREDENTIALS",
    "CRED",
    "CREDS",
    "AUTH",
    "AUTHORIZATION",
    "BEARER",
    "APIKEY",
    "ACCESSKEY",
    "SECRETKEY",
    "PRIVATEKEY",
    "CLIENTSECRET",
    "PAT",
    "COOKIE",
];

/// Words that are secret even next to a descriptive last word: a webhook or connection
/// URL carries its secret inside (`DISCORD_WEBHOOK_URL`).
const STRONG_WORDS: &[&str] = &["WEBHOOK", "WEBHOOKS", "CONNSTR", "CONNECTIONSTRING", "DSN"];

/// Two consecutive words that make a secret.
const SECRET_PAIRS: &[(&str, &str)] = &[
    ("API", "KEY"),
    ("ACCESS", "KEY"),
    ("PRIVATE", "KEY"),
    ("SECRET", "KEY"),
    ("SIGNING", "KEY"),
    ("MASTER", "KEY"),
    ("ENCRYPTION", "KEY"),
    ("CLIENT", "SECRET"),
    ("CONNECTION", "STRING"),
    ("CONN", "STRING"),
    ("CONN", "STR"),
];

/// Word endings that are secret inside a longer word (`GHTOKEN`, `DBPASSWORD`).
const SECRET_ENDINGS: &[&str] = &["TOKEN", "PASSWORD", "PASSWD", "SECRET", "APIKEY"];

/// A last word that says the variable describes a secret rather than holding it:
/// `TOKEN_URL`, `PASSWORD_FILE`, `SSH_AUTH_SOCK`, `AWS_ACCESS_KEY_ID`, `AUTH_TYPE`.
const DESCRIPTORS: &[&str] = &[
    "URL",
    "URLS",
    "URI",
    "ENDPOINT",
    "HOST",
    "HOSTNAME",
    "PORT",
    "SERVER",
    "DOMAIN",
    "REGION",
    "TYPE",
    "KIND",
    "MODE",
    "METHOD",
    "PROVIDER",
    "BACKEND",
    "STORE",
    "FILE",
    "FILES",
    "PATH",
    "DIR",
    "DIRECTORY",
    "FOLDER",
    "LOCATION",
    "LENGTH",
    "LEN",
    "SIZE",
    "EXPIRY",
    "EXPIRES",
    "EXPIRATION",
    "TTL",
    "TIMEOUT",
    "ENABLE",
    "ENABLED",
    "DISABLE",
    "DISABLED",
    "NAME",
    "ID",
    "HELPER",
    "PROGRAM",
    "CMD",
    "COMMAND",
    "SOCK",
    "SOCKET",
    "SCOPE",
    "SCOPES",
    "HEADER",
    "PREFIX",
    "FORMAT",
    "VERSION",
    "ISSUER",
    "AUDIENCE",
    "ALGORITHM",
    "POLICY",
    "PROMPT",
];

/// Words before a final `KEY` that make it a non-secret key (`PUBLIC_KEY`, `SORT_KEY`).
const PLAIN_KEY_PREFIXES: &[&str] = &[
    "PUBLIC",
    "PUB",
    "HOT",
    "SHORTCUT",
    "SORT",
    "PRIMARY",
    "PARTITION",
    "CACHE",
    "REGISTRY",
    "REG",
    "LOOKUP",
    "MAP",
];

/// The words of a name, upper-cased: split at every non-alphanumeric character, at
/// lower-to-upper case changes (`apiKey`), before the last capital of a run followed by a
/// lower-case letter (`APIKey` -> `API`, `Key`) and between letters and digits.
fn words(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in name.split(|c: char| !c.is_alphanumeric()) {
        let chars: Vec<char> = part.chars().collect();
        let mut start = 0;
        for i in 1..chars.len() {
            let (prev, c) = (chars[i - 1], chars[i]);
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            let split = (prev.is_lowercase() && c.is_uppercase())
                || (prev.is_uppercase() && c.is_uppercase() && next_lower)
                || (prev.is_numeric() != c.is_numeric());
            if split {
                out.push(chars[start..i].iter().collect::<String>().to_uppercase());
                start = i;
            }
        }
        if start < chars.len() {
            out.push(chars[start..].iter().collect::<String>().to_uppercase());
        }
    }
    out
}

/// Whether a variable's name says it holds a secret (see the module documentation).
pub fn is_secret_name(name: &str) -> bool {
    let name = name.trim();
    if NOT_SECRET_NAMES.iter().any(|n| name.eq_ignore_ascii_case(n)) {
        return false;
    }
    let w = words(name);
    let Some(last) = w.last() else { return false };
    let has = |list: &[&str], word: &str| list.contains(&word);
    if w.iter().any(|x| has(STRONG_WORDS, x)) {
        return true;
    }
    if w.len() > 1 && has(DESCRIPTORS, last) {
        return false;
    }
    if w.iter().any(|x| has(SECRET_WORDS, x)) {
        return true;
    }
    if w.iter().any(|x| SECRET_ENDINGS.iter().any(|e| x.ends_with(e))) {
        return true;
    }
    if w.windows(2)
        .any(|p| SECRET_PAIRS.contains(&(p[0].as_str(), p[1].as_str())))
    {
        return true;
    }
    if last == "KEY" || last == "KEYS" {
        return match w.len() {
            1 => true,
            n => !has(PLAIN_KEY_PREFIXES, &w[n - 2]),
        };
    }
    false
}

// ---------------------------------------------------------------------------
// Values

fn is_alnum(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

fn is_alnum_dash(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

fn is_url_safe(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

fn is_upper_alnum(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit()
}

/// Token prefixes of well-known services: `(prefix, characters after it, minimum count)`.
/// The whole rest of the value must be made of those characters.
type Prefix = (&'static str, fn(char) -> bool, usize);

const PREFIXES: &[Prefix] = &[
    // GitHub: classic, OAuth, user-to-server, server-to-server, refresh; fine-grained.
    ("ghp_", is_alnum, 30),
    ("gho_", is_alnum, 30),
    ("ghu_", is_alnum, 30),
    ("ghs_", is_alnum, 30),
    ("ghr_", is_alnum, 30),
    ("github_pat_", is_url_safe, 22),
    // GitLab personal access token.
    ("glpat-", is_url_safe, 20),
    // OpenAI, Anthropic (sk-ant-...), DeepSeek and others.
    ("sk-", is_url_safe, 20),
    // Stripe secret and restricted keys.
    ("sk_live_", is_alnum, 16),
    ("sk_test_", is_alnum, 16),
    ("rk_live_", is_alnum, 16),
    ("rk_test_", is_alnum, 16),
    // Slack bot, user, app-level and other tokens.
    ("xoxb-", is_alnum_dash, 10),
    ("xoxp-", is_alnum_dash, 10),
    ("xoxa-", is_alnum_dash, 10),
    ("xoxe-", is_alnum_dash, 10),
    ("xoxr-", is_alnum_dash, 10),
    ("xoxs-", is_alnum_dash, 10),
    ("xapp-", is_alnum_dash, 10),
    // Hugging Face, npm, PyPI.
    ("hf_", is_alnum, 30),
    ("npm_", is_alnum, 30),
    ("pypi-", is_url_safe, 50),
    // Google API key.
    ("AIza", is_url_safe, 30),
    // AWS access key ids (long-lived and temporary).
    ("AKIA", is_upper_alnum, 16),
    ("ASIA", is_upper_alnum, 16),
];

fn has_known_prefix(v: &str) -> bool {
    PREFIXES.iter().any(|&(prefix, ok, min)| {
        v.strip_prefix(prefix)
            .is_some_and(|rest| rest.len() >= min && rest.chars().all(ok))
    })
}

/// `eyJ...` header, payload and signature: three base64url parts.
fn is_jwt(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    v.starts_with("eyJ")
        && parts.len() == 3
        && parts.iter().all(|p| p.len() >= 10 && p.chars().all(is_url_safe))
}

/// `123456789:AA...`: a bot id and a 30+ character secret.
fn is_telegram_token(v: &str) -> bool {
    v.split_once(':').is_some_and(|(id, secret)| {
        (5..=15).contains(&id.len())
            && id.chars().all(|c| c.is_ascii_digit())
            && secret.len() >= 30
            && secret.chars().all(is_url_safe)
    })
}

/// A `scheme://user:password@host` URL anywhere in the value.
fn has_url_password(v: &str) -> bool {
    let mut rest = v;
    while let Some(i) = rest.find("://") {
        let after = &rest[i + 3..];
        let end = after.find(['/', '?', '#', ' ', ';']).unwrap_or(after.len());
        let authority = &after[..end];
        if let Some((userinfo, host)) = authority.rsplit_once('@') {
            if !host.is_empty() && userinfo.split_once(':').is_some_and(|(_, pw)| !pw.is_empty()) {
                return true;
            }
        }
        rest = after;
    }
    false
}

/// Whether a value looks like a credential whatever the variable's name (see the module
/// documentation).
pub fn is_secret_value(value: &str) -> bool {
    let v = value.trim();
    if v.contains("-----BEGIN") && v.contains("PRIVATE KEY") {
        return true;
    }
    if has_url_password(v) {
        return true;
    }
    // `Bearer <token>` or `token <token>` as an HTTP header value would carry it.
    let v = ["bearer ", "token "]
        .iter()
        .find_map(|p| {
            v.get(..p.len())
                .filter(|head| head.eq_ignore_ascii_case(p))
                .map(|_| v[p.len()..].trim_start())
        })
        .unwrap_or(v);
    if v.chars().any(char::is_whitespace) {
        return false;
    }
    has_known_prefix(v) || is_jwt(v) || is_telegram_token(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_split_into_words() {
        assert_eq!(words("GITHUB_TOKEN"), ["GITHUB", "TOKEN"]);
        assert_eq!(words("githubToken"), ["GITHUB", "TOKEN"]);
        assert_eq!(words("APIKey"), ["API", "KEY"]);
        assert_eq!(words("my-api.key"), ["MY", "API", "KEY"]);
        assert_eq!(words("OAUTH2_TOKEN"), ["OAUTH", "2", "TOKEN"]);
        assert_eq!(words("__x__"), ["X"]);
        assert!(words("").is_empty() && words("_-.").is_empty());
    }

    #[test]
    fn secret_names() {
        for name in [
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "githubToken",
            "HF_TOKEN",
            "NPM_TOKENS",
            "TELEGRAM_BOT_TOKEN",
            "CLIENT_SECRET",
            "clientSecret",
            "AZURE_CLIENT_SECRET",
            "MY_SECRETS",
            "DB_PASSWORD",
            "db_password",
            "MYSQL_PWD",
            "PGPASSWORD",
            "SMTP_PASS",
            "SMTP_PASSWD",
            "GPG_PASSPHRASE",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "apiKey",
            "APIKEY",
            "GOOGLE_APIKEY",
            "STRIPE_KEY",
            "ENCRYPTION_KEY",
            "SSH_PRIVATE_KEY",
            "PRIVATE_KEY_PEM",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_ACCESS_KEY",
            "ACCESS_KEY_SECRET",
            "MASTER_KEY",
            "KEY",
            "LICENSE_KEYS",
            "DOCKER_CREDENTIALS",
            "NUGET_CREDENTIAL",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "AUTH",
            "NPM_AUTH",
            "HTTP_AUTHORIZATION",
            "BEARER",
            "API_BEARER",
            "AZURE_DEVOPS_PAT",
            "SESSION_COOKIE",
            "DATABASE_CONNECTION_STRING",
            "SQL_CONN_STR",
            "AzureWebJobsStorageConnectionString",
            "SLACK_WEBHOOK",
            "DISCORD_WEBHOOK_URL",
            "SENTRY_DSN",
        ] {
            assert!(is_secret_name(name), "{name} should be secret");
        }
    }

    #[test]
    fn plain_names() {
        for name in [
            // Windows and common tools.
            "Path",
            "PATHEXT",
            "PSModulePath",
            "TEMP",
            "USERPROFILE",
            "USERDOMAIN",
            "LOGONSERVER",
            "SESSIONNAME",
            "COMPUTERNAME",
            "NUMBER_OF_PROCESSORS",
            "PROCESSOR_ARCHITECTURE",
            "OneDrive",
            "JAVA_HOME",
            "RUST_LOG",
            "TOKENIZERS_PARALLELISM",
            // Unix shells' working directory.
            "PWD",
            "OLDPWD",
            "pwd",
            // Secret words only inside longer words.
            "PWDHELPER",
            "KEYBOARD_LAYOUT",
            "KEY_LAYOUT",
            "KEYMAP",
            "HOTKEY",
            "HOTKEY_TOGGLE",
            "AUTHOR",
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "OAUTH",
            "GIT_ASKPASS",
            "SSH_ASKPASS",
            "BYPASS_PROXY",
            "COMPASS",
            "PATCH",
            "PATTERN",
            "MONKEY",
            // They describe a secret, they do not hold one.
            "TOKEN_URL",
            "OAUTH_TOKEN_ENDPOINT",
            "PASSWORD_FILE",
            "SECRETS_DIR",
            "PASSWORD_STORE_DIR",
            "SSH_AUTH_SOCK",
            "AUTH_TYPE",
            "AUTH_DOMAIN",
            "AWS_ACCESS_KEY_ID",
            "GIT_CREDENTIAL_HELPER",
            "GCM_CREDENTIAL_STORE",
            "API_KEY_HEADER",
            "SECRET_NAME",
            "JWT_TOKEN_EXPIRY",
            // Keys that are not secret.
            "PUBLIC_KEY",
            "SSH_PUB_KEY",
            "HOT_KEY",
            "SORT_KEY",
            "REGISTRY_KEY",
            "",
            "   ",
        ] {
            assert!(!is_secret_name(name), "{name:?} should not be secret");
        }
    }

    #[test]
    fn secret_values() {
        let gh = format!("ghp_{}", "a1B2".repeat(9));
        let pat = format!("github_pat_{}_{}", "11ABCDEFG0".repeat(3), "x".repeat(40));
        for value in [
            gh.as_str(),
            &pat,
            "glpat-abcdefghij0123456789",
            "sk-proj-abcdefghijklmnop0123456789",
            "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789",
            concat!("sk_live_", "abcdefghij0123456789"),
            concat!("xoxb-", "1234567890-0987654321-AbCdEfGhIjKlMnOp"),
            "hf_abcdefghijklmnopqrstuvwxyz0123456789",
            "AIzaSyA-1234567890abcdefghijklmnopqrstu",
            "AKIAIOSFODNN7EXAMPLE",
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
            "123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw",
            "  ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  ",
            "Bearer ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----",
            "postgres://app:s3cret@db.example.com:5432/app",
            "https://user:pw@example.com",
            "x;mongodb+srv://u:p@cluster0.example.net/db",
        ] {
            assert!(is_secret_value(value), "{value} should be secret");
        }
    }

    #[test]
    fn plain_values() {
        for value in [
            "",
            "C:\\Users\\me\\AppData\\Local\\Temp",
            "%USERPROFILE%\\bin;C:\\tools",
            ".COM;.EXE;.BAT",
            "AMD64",
            "16",
            "en_US.UTF-8",
            "debug",
            // Prefixes without a real token after them.
            "sk-",
            "sk-short",
            "ghp_short",
            "ghp_has spaces in it but is long enough to match",
            "skeleton-key-of-the-castle-and-more",
            "AKIA_not_upper_alnum_at_all",
            "AKIAIOSF",
            "hf_cache",
            "xoxb-",
            // Not a JWT: wrong prefix or part count.
            "eyJhbGciOiJIUzI1NiJ9",
            "abc.def.ghi",
            // Not a Telegram token.
            "12:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw",
            "123456789:short",
            "C:\\Program Files\\App",
            "10:30",
            // URLs without a password.
            "https://example.com/path?a=b",
            "https://user@example.com",
            "https://user:@example.com",
            "file:///C:/x",
            "http://proxy.local:8080",
            "-----BEGIN PUBLIC KEY-----\nMIIB\n-----END PUBLIC KEY-----",
        ] {
            assert!(!is_secret_value(value), "{value:?} should not be secret");
        }
    }

    #[test]
    fn empty_values_are_never_hidden() {
        assert!(is_secret("GITHUB_TOKEN", "x"));
        assert!(!is_secret("GITHUB_TOKEN", ""));
        assert!(is_secret("SOMETHING", "ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        assert!(!is_secret("SOMETHING", "plain"));
    }

    #[test]
    fn masking_shows_only_the_length() {
        let m = masked("ghp_secret€");
        assert_eq!(m, "\u{2022}".repeat(8) + " (11 chars)");
        assert!(!m.contains('g') && !m.contains('t'));
        assert_eq!(masked("x"), "\u{2022}".repeat(8) + " (1 char)");
    }
}
