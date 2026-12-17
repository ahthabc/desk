//! One unattended setting for the enrolled service. The registry is only
//! a UI projection. Only the protected service store is authoritative.
use super::*;
use crate::{
    bridge::{ServiceMode, ServiceScope},
    enroll::Identity,
};
use serde::{Deserialize, Serialize};
use std::fs;

const FILE: &str = "unattended-v1.json";
const LEGACY: &str = "handoff-v1.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    enrollment: String,
    owner: String,
    use_server_policy: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Limited {
    enrollment: String,
    owner: String,
    controller: String,
}

pub(crate) fn read(store: &Store, binding: &str) -> Option<ServiceMode> {
    let current = store.0.join(FILE);
    let legacy = !current.try_exists().ok()?;
    let path = if legacy {
        store.0.join(LEGACY)
    } else {
        current
    };
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let data = fs::read(path).ok()?;
    let (enrollment, owner, scope) = if legacy {
        let a: Limited = serde_json::from_slice(&data).ok()?;
        if a.controller.len() != 32
            || !a
                .controller
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return None;
        }
        (
            a.enrollment,
            a.owner,
            ServiceScope::LegacyLogin(a.controller),
        )
    } else {
        let a: Approval = serde_json::from_slice(&data).ok()?;
        if !a.use_server_policy {
            return None;
        }
        (a.enrollment, a.owner, ServiceScope::ServerPolicy)
    };
    let tail = owner.strip_prefix("S-1-")?;
    if enrollment != binding
        || tail.split('-').count() < 3
        || !tail
            .split('-')
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some(ServiceMode { owner, scope })
}

fn publish(mode: Option<&ServiceMode>) -> Result<()> {
    mode_status::publish(mode.map(|m| {
        (
            m.owner.as_str(),
            matches!(m.scope, ServiceScope::LegacyLogin(_)),
        )
    }))
}

pub(crate) fn refresh(store: &Store, binding: &str, hub: &Hub) {
    let mode = read(store, binding);
    let _ = publish(mode.as_ref());
    hub.service_mode(mode);
}

fn unlink(store: &Store, name: &str) -> Result<()> {
    match fs::remove_file(store.0.join(name)) {
        Ok(()) => store.note("unattended mode revoked"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

pub(crate) fn remove(store: &Store) -> Result<()> {
    unlink(store, LEGACY)?;
    unlink(store, FILE)
}

fn save(store: &Store, approval: &Approval) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(&store.0)?;
    serde_json::to_writer(&mut file, approval)?;
    file.as_file().sync_all()?;
    unlink(store, LEGACY)?;
    file.persist(store.0.join(FILE))?;
    store.note("unattended mode enabled by desktop owner");
    Ok(())
}

/// A different administrator's credentials in a UAC dialog do not authorize
/// this desktop. Verify both the interactive shell and the caller's token.
fn owner() -> Result<(u64, String)> {
    let stamp = desk_capture::active_session(desk_capture::Scope::Login)?;
    let sid = elevation::user_sid()?;
    unsafe {
        let mut pid = 0;
        ensure!(GetWindowThreadProcessId(GetShellWindow(), &mut pid) != 0 && pid != 0);
        let shell = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        ensure!(!shell.is_null(), "无法核实当前桌面用户");
        let shell = OwnedHandle::from_raw_handle(shell);
        ensure!(
            sid != "S-1-5-18" && process_user_sid(shell.as_raw_handle())? == sid,
            "请用当前 Windows 桌面用户自己的管理员权限进行授权"
        );
    }
    Ok((stamp, sid))
}

fn online(store: &Store) -> Result<()> {
    let status = crate::status(store)?;
    ensure!(
        status.contains(" state=active signal=online "),
        "设备须已审批并在线"
    );
    Ok(())
}

pub(crate) fn manage(args: &[String]) -> Result<()> {
    let [action] = args else {
        bail!("invalid mode request")
    };
    if action == "status" {
        println!("mode={}", mode_status::status()?);
        return Ok(());
    }
    ensure!(matches!(action.as_str(), "enable" | "disable"));
    if !elevation::elevated() {
        ensure!(
            elevation::standing() != elevation::Standing::Standard,
            "请使用本机管理员账号设置无人值守"
        );
        let _apt = elevation::Apartment::enter()?;
        let (_, code) = elevation::run_elevated(&format!("unattended {action}"))?;
        ensure!(
            code == 0,
            "未能更改无人值守模式，请检查设备状态和管理员确认"
        );
        return Ok(());
    }

    let store = Store::system()?;
    let _enrollment = store.lock("enrollment.lock")?;
    let id = Identity::read(&store)?;
    let (server, enrollment) = id.service_binding()?;
    let existing = read(&store, &enrollment);
    if let Some(mode) = &existing {
        ensure!(
            mode.owner == elevation::user_sid()?,
            "请使用已授权的 Windows 账号更改设置"
        );
    }
    if action == "disable" {
        remove(&store)?;
        return publish(None);
    }
    // Do not accept opt-in from a live Desk session. Keep the same lock
    // through the local confirmation so a new session cannot race it.
    let _guard = store.lock("unattended.lock").context("请先结束远程连接")?;
    online(&store)?;
    let account = owner()?;
    let prompt = wide(format!(
        "为当前 Windows 用户开启无人值守吗？\n\n服务器：{server}\n设备 ID：{}\nWindows 用户 SID：{}\n\n后台已授予或今后授予完全控制和安全桌面权限的账号，可以直接控制此用户的本机控制台，Windows 登录后可自动进入桌面。无需逐次在本机确认。\n\n此设置将替换此前的限定授权。可在本机远控模式中关闭。",
        id.reply.device_id, account.1
    ));
    let choice = unsafe {
        MessageBoxW(
            null_mut(),
            prompt.as_ptr(),
            wide("Desk · 无人值守").as_ptr(),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
        )
    };
    ensure!(choice == IDYES, "已取消，未更改授权");
    ensure!(owner()? == account, "Windows 用户或会话已变化");
    online(&store)?;
    ensure!(Identity::read(&store)?.service_binding()?.1 == enrollment);
    save(
        &store,
        &Approval {
            enrollment: enrollment.clone(),
            owner: account.1,
            use_server_policy: true,
        },
    )?;
    let mode = read(&store, &enrollment);
    if mode.is_none() || publish(mode.as_ref()).is_err() {
        remove(&store)?;
        bail!("无法核对无人值守设置，已撤销");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_requires_exact_binding_and_can_be_revoked() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store(temp.path().to_owned());
        let mut approval = Approval {
            enrollment: "binding".into(),
            owner: "S-1-5-21-123-456-789-1000".into(),
            use_server_policy: true,
        };
        assert!(read(&store, "binding").is_none());
        save(&store, &approval)?;
        let mode = read(&store, "binding").unwrap();
        assert_eq!(mode.owner, approval.owner);
        assert!(matches!(mode.scope, ServiceScope::ServerPolicy));
        assert!(read(&store, "other").is_none());
        remove(&store)?;
        assert!(read(&store, "binding").is_none());
        save(&store, &approval)?;
        store.clear()?;
        assert!(read(&store, "binding").is_none());
        approval.use_server_policy = false;
        save(&store, &approval)?;
        assert!(read(&store, "binding").is_none());
        fs::write(store.0.join(FILE), b"{")?;
        assert!(read(&store, "binding").is_none());
        Ok(())
    }

    #[test]
    fn old_approval_never_becomes_general_access() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store(temp.path().to_owned());
        let owner = "S-1-5-21-1-2-3-4";
        for controller in [
            "",
            "*",
            "test",
            "0123456789ABCDEF0123456789ABCDEF",
            "0123456789abcdef0123456789abcdef",
        ] {
            let old =
                serde_json::json!({"owner":owner,"controller":controller,"enrollment":"binding"});
            fs::write(store.0.join(LEGACY), serde_json::to_vec(&old)?)?;
            let mode = read(&store, "binding");
            if controller == "0123456789abcdef0123456789abcdef" {
                assert!(
                    matches!(mode.unwrap().scope, ServiceScope::LegacyLogin(c) if c == controller)
                );
            } else {
                assert!(mode.is_none());
            }
        }
        assert!(read(&store, "other").is_none());
        save(
            &store,
            &Approval {
                enrollment: "binding".into(),
                owner: owner.into(),
                use_server_policy: true,
            },
        )?;
        assert!(!store.0.join(LEGACY).exists());
        remove(&store)?;
        assert!(read(&store, "binding").is_none());
        Ok(())
    }
}
