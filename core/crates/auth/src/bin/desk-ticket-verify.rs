//! 校验签名票据并打印票据字段。
//!
//! 用法：
//!   desk-ticket-verify --public-key <hex> --key-id <id> --device-id <id> \
//!       --boot-ms <毫秒> --now-ms <毫秒> --ticket <hex> --signature <hex>
//!
//! 参数也可写成 `--name=value`，例如 `--device-id=--node`。
//! 校验通过时退出码为 0，标准输出为八行 `字段=值`。文本值中的反斜线和控制字符会转义。
//! 失败时退出码为 1，原因写入标准错误。

use std::collections::HashMap;
use std::process::ExitCode;

use desk_auth::{TicketVerifier, TrustedKey};
use desk_proto::v1::{Permission, SignedTicket};

const OPTION_NAMES: [&str; 7] = [
    "public-key",
    "key-id",
    "device-id",
    "boot-ms",
    "now-ms",
    "ticket",
    "signature",
];

fn main() -> ExitCode {
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .map_err(|_| "arguments must be valid UTF-8".to_string())
        })
        .collect::<Result<Vec<_>, _>>();

    match args.and_then(|args| run(&args)) {
        Ok(output) => {
            print!("{output}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<String, String> {
    let options = parse_options(args)?;
    let get = |name: &str| {
        options
            .get(name)
            .copied()
            .ok_or_else(|| format!("missing --{name}"))
    };

    let public_key: [u8; 32] = decode_hex("public-key", get("public-key")?)?
        .try_into()
        .map_err(|_| "--public-key must be 32 bytes".to_string())?;
    let trusted = TrustedKey::from_bytes(get("key-id")?, &public_key)
        .map_err(|e| format!("--public-key is not a valid Ed25519 key: {e}"))?;
    let device_id = get("device-id")?;
    let boot_ms = parse_ms("boot-ms", get("boot-ms")?)?;
    let now_ms = parse_ms("now-ms", get("now-ms")?)?;
    let signed = SignedTicket {
        ticket: decode_hex("ticket", get("ticket")?)?,
        signature: decode_hex("signature", get("signature")?)?,
    };

    let mut verifier = TicketVerifier::new(device_id, vec![trusted]);
    verifier.set_boot_baseline_once(boot_ms);
    let ticket = verifier
        .accept(&signed, now_ms)
        .map_err(|e| e.to_string())?;

    let permission = match ticket.permission() {
        Permission::View => "view",
        Permission::Control => "control",
        Permission::Unspecified => "unspecified",
    };
    Ok(format!(
        "session_id={}\nuser_id={}\nusername={}\ndevice_id={}\npermission={permission}\n\
         issued_at_ms={}\nexpires_at_ms={}\nreconnect_of={}\n",
        escape_value(&ticket.session_id),
        escape_value(&ticket.user_id),
        escape_value(&ticket.username),
        escape_value(&ticket.device_id),
        ticket.issued_at_ms,
        ticket.expires_at_ms,
        escape_value(&ticket.reconnect_of),
    ))
}

fn escape_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str(r"\\"),
            '\r' => escaped.push_str(r"\r"),
            '\n' => escaped.push_str(r"\n"),
            '\t' => escaped.push_str(r"\t"),
            '\u{2028}' | '\u{2029}' => escaped.extend(ch.escape_unicode()),
            ch if ch.is_control() => escaped.extend(ch.escape_unicode()),
            ch => escaped.push(ch),
        }
    }
    escaped
}

fn parse_options(args: &[String]) -> Result<HashMap<&str, &str>, String> {
    let mut options = HashMap::new();
    let mut iter = args.iter().map(String::as_str);
    while let Some(flag) = iter.next() {
        let option = flag
            .strip_prefix("--")
            .ok_or_else(|| format!("unexpected argument `{flag}`"))?;
        let (name, inline_value) = match option.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (option, None),
        };
        if !OPTION_NAMES.contains(&name) {
            return Err(format!("unknown option --{name}"));
        }
        if options.contains_key(name) {
            return Err(format!("duplicate option --{name}"));
        }
        let value = inline_value
            .or_else(|| iter.next().filter(|value| !value.starts_with("--")))
            .ok_or_else(|| format!("missing value for --{name}"))?;
        options.insert(name, value);
    }
    Ok(options)
}

fn decode_hex(name: &str, value: &str) -> Result<Vec<u8>, String> {
    hex::decode(value).map_err(|e| format!("--{name} is not hex: {e}"))
}

fn parse_ms(name: &str, value: &str) -> Result<i64, String> {
    value
        .parse()
        .map_err(|e| format!("--{name} is not an integer: {e}"))
}
