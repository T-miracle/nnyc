//! Protected installer-owned files shared by the console helper and boot host.
use anyhow::{Context, Result, bail, ensure};


use serde::Serialize;
use std::{

    ffi::{OsStr, OsString, c_void},
    fs::{self, File},
    io::{self, Write},
    mem::size_of,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
        io::FromRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr,


};

use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
};


const TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
fn wide(path: &OsStr) -> Vec<u16> { path.encode_wide().chain(Some(0)).collect() }
struct LocalAllocation(*mut c_void);
impl Drop for LocalAllocation {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

unsafe fn sid_string(sid: PSID) -> Result<String> {
    let mut value = ptr::null_mut();
    ensure!(
        unsafe { ConvertSidToStringSidW(sid, &mut value) } != 0,
        "cannot inspect installation trustee"
    );
    let _allocation = LocalAllocation(value.cast());
    let length = (0..256)
        .position(|i| unsafe { *value.add(i) } == 0)
        .context("invalid trustee SID")?;
    Ok(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(value, length)
    }))
}

fn trusted(sid: PSID) -> Result<bool> {
    ensure!(!sid.is_null(), "installation ACL has no owner");
    Ok(unsafe {
        IsWellKnownSid(sid, WinLocalSystemSid) != 0
            || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
            || sid_string(sid)? == TRUSTED_INSTALLER
    })
}

/// Accept only install directories owned by system administrators or TrustedInstaller that do not
/// grant modification privileges to other trustees. The credential file also excludes general read access.
pub fn protected_acl(path: &Path, private_file: bool) -> Result<()> {
    unsafe {
        let (mut owner, mut acl, mut descriptor) =
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let rc = GetNamedSecurityInfoW(
            wide(path.as_os_str()).as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut acl,
            ptr::null_mut(),
            &mut descriptor,
        );
        ensure!(rc == ERROR_SUCCESS, "cannot verify installation ACL ({rc})");
        let _allocation = LocalAllocation(descriptor);
        ensure!(
            trusted(owner)? && !acl.is_null(),
            "installation ownership or DACL is unsafe"
        );
        let mut mask = FILE_WRITE_DATA
            | FILE_APPEND_DATA
            | FILE_WRITE_EA
            | FILE_WRITE_ATTRIBUTES
            | FILE_DELETE_CHILD
            | DELETE
            | WRITE_DAC
            | WRITE_OWNER
            | GENERIC_WRITE
            | GENERIC_ALL;
        if private_file {
            mask |= FILE_READ_DATA | GENERIC_READ;
        }
        for i in 0..u32::from((*acl).AceCount) {
            let mut entry = ptr::null_mut();
            ensure!(
                GetAce(acl, i, &mut entry) != 0 && !entry.is_null(),
                "unreadable installation ACL"
            );
            let header = &*entry.cast::<ACE_HEADER>();
            if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0
                || u32::from(header.AceType) == ACCESS_DENIED_ACE_TYPE
            {
                continue;
            }
            ensure!(
                u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE,
                "unsupported installation permission type"
            );
            let allowed = &*entry.cast::<ACCESS_ALLOWED_ACE>();
            if allowed.Mask & mask != 0 {
                ensure!(
                    trusted(ptr::addr_of!(allowed.SidStart).cast_mut().cast())?,
                    "unexpected trustee has access to startup status"
                );
            }
        }
    }
    Ok(())
}

pub fn validate_local_source(path: &Path) -> Result<()> {
    let mut components = path.components();
    let drive = match components.next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
            _ => bail!("status input requires a local absolute path"),
        },
        _ => bail!("status input requires a local absolute path"),
    };
    ensure!(
        matches!(components.next(), Some(Component::RootDir)),
        "status input requires an absolute path"
    );
    let root = wide(OsStr::new(&format!("{}:\\", char::from(drive))));
    ensure!(
        unsafe { GetDriveTypeW(root.as_ptr()) } == 3,
        "status input must be on a fixed local drive"
    );
    let mut parent = PathBuf::from(OsString::from_wide(&root[..root.len() - 1]));
    for c in components {
        let Component::Normal(name) = c else {
            bail!("invalid status input path")
        };
        ensure!(
            !name.encode_wide().any(|v| v == 58),
            "invalid status input path"
        );
        parent.push(name);
        ensure!(
            fs::symlink_metadata(&parent)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "linked status input paths are not supported"
        );
    }
    Ok(())
}

pub fn store(destination: &Path, config: &impl Serialize) -> Result<()> {
    let directory = destination.parent().context("missing install directory")?;
    let mut descriptor = ptr::null_mut();
    unsafe {
        ensure!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                windows_sys::core::w!("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)"),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut()
            ) != 0,
            "cannot create protected status ACL"
        );
    }
    let _descriptor = LocalAllocation(descriptor);
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let mut temporary = tempfile::Builder::new()
        .prefix(".startup-")
        .suffix(".tmp")
        .make_in(directory, |path| unsafe {
            let handle = CreateFileW(
                wide(path.as_os_str()).as_ptr(),
                GENERIC_READ | GENERIC_WRITE | DELETE,
                FILE_SHARE_READ | FILE_SHARE_DELETE,
                &security,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            );
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            Ok(File::from_raw_handle(handle))
        })?;
    protected_acl(temporary.path(), true)?;
    serde_json::to_writer(&mut temporary, config)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(destination)?;
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_NAME: &str = "host-enrollment.json";
    /// The installed client needs to display the disable action without opening the private proof.
    #[test]
    fn ordinary_user_can_find_enrollment_filename_without_reading_proof() {
        use std::os::windows::io::AsRawHandle;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        fs::write(&path, b"fixture").unwrap();
        let file = OpenOptions::new()
            .access_mode(READ_CONTROL | WRITE_DAC)
            .open(&path)
            .unwrap();
        unsafe {
            let mut original = ptr::null_mut();
            let rc = GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut original,
            );
            assert_eq!(rc, ERROR_SUCCESS);
            let _original = LocalAllocation(original);
            let mut restricted = ptr::null_mut();
            assert_ne!(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    windows_sys::core::w!("D:P(A;;FA;;;SY)(A;;FA;;;BA)"),
                    SDDL_REVISION_1,
                    &mut restricted,
                    ptr::null_mut()
                ),
                0
            );
            let _restricted = LocalAllocation(restricted);
            assert_ne!(
                SetKernelObjectSecurity(
                    file.as_raw_handle(),
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    restricted
                ),
                0
            );
            let is_file = path.is_file();
            let listed = fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .any(|e| e.file_name() == FILE_NAME);
            let readable = File::open(&path).is_ok();
            let elevated = windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0;
            assert_ne!(
                SetKernelObjectSecurity(
                    file.as_raw_handle(),
                    DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
                    original
                ),
                0
            );
            println!("elevated={elevated} is_file={is_file} listed={listed} readable={readable}");
            assert!(listed && is_file);
            if !elevated {
                assert!(!readable);
            }
        }
    }

}
