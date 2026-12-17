//! Running this program again with the administrator's consent (UAC). Only
//! local one-shot actions use it, and nothing here decides what the child does.
use super::*;
use anyhow::bail;
use windows_sys::Win32::{
    NetworkManagement::NetManagement::{
        LOCALGROUP_MEMBERS_INFO_0, MAX_PREFERRED_LENGTH, NERR_Success, NetApiBufferFree,
        NetLocalGroupGetMembers,
    },
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
};

/// BUILTIN\Administrators.
const ADMINISTRATORS: &str = "S-1-5-32-544";

/// Whether this process already runs with an administrator token.
pub fn elevated() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

/// What this process may ask Windows for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// It holds an administrator token already.
    Elevated,
    /// The account belongs to the Administrators group, but this process does
    /// not hold that token. Windows may ask the account itself.
    Administrator,
    /// The account does not belong to the Administrators group. A prompt would
    /// ask for somebody else's credentials.
    Standard,
}

/// What Windows says about this account, see `Facts::standing`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    /// The process token already is an administrator token.
    pub elevated: bool,
    /// The token is one of the two an administrator gets where UAC splits
    /// tokens, and the other one is elevated.
    pub linked: bool,
    /// The user, or a group of its token, is listed in the local Administrators
    /// group. Windows 11's administrator protection gives an administrator one
    /// deprivileged token and no linked one, so the group's own list is asked.
    pub listed: bool,
}

/// Whether the token has a linked elevated one, as an administrator's ordinary
/// process has where UAC splits tokens.
fn linked_token() -> bool {
    let mut token = HANDLE::default();
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut linked = HANDLE::default();
        let found = GetTokenInformation(
            token.as_raw_handle(),
            TokenLinkedToken,
            (&mut linked as *mut HANDLE).cast(),
            size_of::<HANDLE>() as u32,
            null_mut(),
        ) != 0;
        if found && !linked.is_null() {
            CloseHandle(linked);
        }
        found
    }
}

pub(super) fn sid_text(sid: PSID) -> Result<String> {
    let mut text = null_mut();
    unsafe {
        check(ConvertSidToStringSidW(sid, &mut text))?;
        let text = Local(text.cast());
        let mut len = 0;
        while *text.0.cast::<u16>().add(len) != 0 {
            len += 1;
        }
        ensure!(len > 0);
        Ok(String::from_utf16_lossy(std::slice::from_raw_parts(
            text.0.cast::<u16>(),
            len,
        )))
    }
}

/// SIDs as text: the user of this process's token, then of every group the
/// token lists, deny-only ones included.
fn token_sids() -> Result<Vec<String>> {
    let mut token = HANDLE::default();
    unsafe {
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        let mut buffer = Vec::<u64>::new();
        let read = |class: TOKEN_INFORMATION_CLASS, buffer: &mut Vec<u64>| {
            let mut size = 0;
            GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut size);
            ensure!(size > 0 && size < 64 * 1024);
            buffer.resize((size as usize).div_ceil(8), 0);
            check(GetTokenInformation(
                token.as_raw_handle(),
                class,
                buffer.as_mut_ptr().cast(),
                size,
                &mut size,
            ))
        };
        read(TokenUser, &mut buffer)?;
        let mut sids = vec![sid_text(
            (*(buffer.as_ptr() as *const TOKEN_USER)).User.Sid,
        )?];
        read(TokenGroups, &mut buffer)?;
        let groups = &*(buffer.as_ptr() as *const TOKEN_GROUPS);
        for group in std::slice::from_raw_parts(groups.Groups.as_ptr(), groups.GroupCount as usize)
        {
            sids.push(sid_text(group.Sid)?);
        }
        Ok(sids)
    }
}

/// The user of this process's token, as a SID.
pub(super) fn user_sid() -> Result<String> {
    Ok(token_sids()?[0].clone())
}

/// The accounts and groups named in the local Administrators group. The group
/// is looked up by its SID, since Windows translates its name.
fn administrators() -> Result<Vec<String>> {
    let mut well_known = null_mut();
    let (mut name, mut domain) = ([0u16; 256], [0u16; 256]);
    let (mut name_len, mut domain_len) = (name.len() as u32, domain.len() as u32);
    let mut kind = 0;
    let mut buffer = null_mut();
    let (mut read, mut total) = (0, 0);
    unsafe {
        check(AllocateAndInitializeSid(
            &SECURITY_NT_AUTHORITY,
            2,
            32,
            544,
            0,
            0,
            0,
            0,
            0,
            0,
            &mut well_known,
        ))?;
        let found = LookupAccountSidW(
            null(),
            well_known,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        ) != 0;
        FreeSid(well_known);
        ensure!(found, "cannot name the Administrators group");
        let status = NetLocalGroupGetMembers(
            null(),
            name.as_ptr(),
            0,
            &mut buffer,
            MAX_PREFERRED_LENGTH,
            &mut read,
            &mut total,
            null_mut(),
        );
        ensure!(
            status == NERR_Success,
            "cannot list the Administrators group: {status}"
        );
        let members =
            std::slice::from_raw_parts(buffer.cast::<LOCALGROUP_MEMBERS_INFO_0>(), read as usize);
        let sids = members
            .iter()
            .map(|member| sid_text(member.lgrmi0_sid))
            .collect::<Result<Vec<_>>>();
        NetApiBufferFree(buffer.cast());
        ensure!(
            read == total,
            "the Administrators group is not listed completely"
        );
        sids
    }
}

/// Whether one of `sids` is named in `members`.
fn member(sids: &[String], members: &[String]) -> bool {
    members.iter().any(|member| sids.contains(member))
}

impl Facts {
    pub fn read() -> Self {
        let token = token_sids().unwrap_or_default();
        // Where the group cannot be listed, the token's own entry stands in.
        let listed = administrators()
            .map(|members| member(&token, &members))
            .unwrap_or_else(|_| token.iter().any(|sid| sid == ADMINISTRATORS));
        Self {
            elevated: elevated(),
            linked: linked_token(),
            listed,
        }
    }

    pub fn standing(self) -> Standing {
        match (self.elevated, self.linked || self.listed) {
            (true, _) => Standing::Elevated,
            (_, true) => Standing::Administrator,
            (_, false) => Standing::Standard,
        }
    }
}

pub fn standing() -> Standing {
    Facts::read().standing()
}

/// What `desk-agent account` prints. No administrator rights are needed.
pub fn print_account() -> Result<()> {
    let facts = Facts::read();
    println!(
        "elevated={} linked={} listed={} standing={}",
        u8::from(facts.elevated),
        u8::from(facts.linked),
        u8::from(facts.listed),
        match facts.standing() {
            Standing::Elevated => "elevated",
            Standing::Administrator => "administrator",
            Standing::Standard => "standard",
        }
    );
    Ok(())
}

/// COM on this thread, as ShellExecuteEx needs it. Balanced on drop.
pub(super) struct Apartment;

impl Apartment {
    pub(super) fn enter() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        ensure!(hr >= 0, "COM initialization failed");
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

/// Runs this program again with `arguments` through UAC consent and waits for
/// it. Gives the child's process id and exit code: what it has to say comes
/// back through a pipe of the caller, see enroll_gui::result_pipe.
pub(super) fn run_elevated(arguments: &str) -> Result<(u32, u32)> {
    let file = wide(std::env::current_exe()?);
    let verb = wide("runas");
    let args = wide(arguments);
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as _,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    unsafe {
        // 1223: the administrator declined, which is an answer, not a failure.
        if ShellExecuteExW(&mut launch) == 0 {
            if io::Error::last_os_error().raw_os_error() == Some(1223) {
                bail!("已取消管理员确认");
            }
            check(0)?;
        }
        ensure!(!launch.hProcess.is_null());
        let process = OwnedHandle::from_raw_handle(launch.hProcess);
        let pid = GetProcessId(process.as_raw_handle());
        ensure!(pid != 0);
        ensure!(WaitForSingleObject(process.as_raw_handle(), INFINITE) == WAIT_OBJECT_0);
        let mut exit = 1;
        check(GetExitCodeProcess(process.as_raw_handle(), &mut exit))?;
        Ok((pid, exit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn membership_names_the_user_or_one_of_the_groups_of_its_token() {
        let user = "S-1-5-21-7-1001".to_owned();
        let sids = [
            user.clone(),
            "S-1-5-21-9-55".to_owned(),
            "S-1-5-32-545".to_owned(),
        ];
        assert!(member(&sids, &[user]));
        assert!(member(
            &sids,
            &["S-1-5-21-9-55".to_owned(), "S-1-5-21-8-1001".to_owned()]
        ));
        assert!(!member(&sids, &["S-1-5-21-8-1001".to_owned()]));
        assert!(!member(&sids, &[]));
    }

    #[test]
    fn only_an_account_outside_the_administrators_group_is_refused() {
        use Standing::{Administrator, Elevated, Standard};
        assert_eq!(
            Facts {
                elevated: true,
                linked: false,
                listed: false
            }
            .standing(),
            Elevated
        );
        // An administrator's ordinary process: with the linked token of a
        // split one, and without it under administrator protection.
        for facts in [
            Facts {
                elevated: false,
                linked: true,
                listed: false,
            },
            Facts {
                elevated: false,
                linked: false,
                listed: true,
            },
        ] {
            assert_eq!(facts.standing(), Administrator, "{facts:?}");
        }
        // A standard account would be asked for somebody else's credentials.
        assert_eq!(
            Facts {
                elevated: false,
                linked: false,
                listed: false
            }
            .standing(),
            Standard
        );
    }

    #[test]
    fn the_facts_of_this_account_come_from_windows() {
        // Read-only, and the same numbers as `desk-agent account`.
        let facts = Facts::read();
        assert_eq!(facts.elevated, unsafe { IsUserAnAdmin() != 0 });
        let token = token_sids().unwrap();
        if let Ok(members) = administrators() {
            assert_eq!(facts.listed, member(&token, &members));
        }
        assert_eq!(
            standing(),
            match facts.elevated || facts.linked || facts.listed {
                true if facts.elevated => Standing::Elevated,
                true => Standing::Administrator,
                false => Standing::Standard,
            }
        );
    }
}
