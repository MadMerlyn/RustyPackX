//! Explorer context menu registration (Windows only).

use crate::actions::ActionResult;
use crate::opts::Parsed;

#[cfg(windows)]
mod imp {
    use std::path::{Path, PathBuf};

    use winreg::RegKey;
    use winreg::enums::HKEY_CLASSES_ROOT;

    const KEY_NAME: &str = "RustyPackX";

    pub fn is_admin() -> bool {
        // SAFETY: IsUserAnAdmin takes no arguments.
        unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
    }

    /// Relaunches this executable elevated with the given arguments.
    pub fn restart_as_admin(args: &[&str]) -> bool {
        use std::os::windows::ffi::OsStrExt;
        let Ok(exe) = std::env::current_exe() else { return false };
        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        let verb = wide("runas".as_ref());
        let file = wide(exe.as_os_str());
        let params = wide(args.join(" ").as_ref());
        // SAFETY: all strings are NUL terminated UTF-16 that outlive the call.
        let result = unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                std::ptr::null(),
                windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
            )
        };
        result as isize > 32
    }

    fn sub_menu(parent: &RegKey, name: &str, label: &str, command: &str, icon: &Path) -> std::io::Result<()> {
        let (key, _) = parent.create_subkey(format!("shell\\{name}"))?;
        key.set_value("MUIVerb", &label)?;
        key.set_value("Icon", &format!("{},0", icon.display()))?;
        let (cmd, _) = key.create_subkey("command")?;
        cmd.set_value("", &command)
    }

    pub fn unregister() -> std::io::Result<()> {
        let root = RegKey::predef(HKEY_CLASSES_ROOT);
        for key in [format!("*\\shell\\{KEY_NAME}"), format!("Directory\\shell\\{KEY_NAME}")] {
            match root.delete_subkey_all(&key) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn register() -> std::io::Result<()> {
        unregister()?;
        let exe: PathBuf = std::env::current_exe()?;
        let e = exe.display();
        let root = RegKey::predef(HKEY_CLASSES_ROOT);

        let (files, _) = root.create_subkey(format!("*\\shell\\{KEY_NAME}"))?;
        files.set_value("AppliesTo", &".iso OR .cci")?;
        files.set_value("MUIVerb", &KEY_NAME)?;
        files.set_value("SubCommands", &"")?;
        files.set_value("Icon", &format!("{e},0"))?;
        files.set_value("Version", &rustypackx_core::VERSION)?;
        let file_menus = [
            ("01ConvertToISO", "Convert to ISO", "-a=convert -i \"%L\" -w"),
            ("02ConvertToISOScrub", "Convert to ISO (Scrub)", "-a=convert -i \"%L\" -s -w"),
            ("03ConvertToISOTrimScrub", "Convert to ISO (TrimScrub)", "-a=convert -i \"%L\" -t -w"),
            ("04ConvertToCCI", "Convert to CCI", "-a=convert -i \"%L\" -c -w"),
            ("05ConvertToCCIScrub", "Convert to CCI (Scrub)", "-a=convert -i \"%L\" -s -c -w"),
            ("06ConvertToCCITrimScrub", "Convert to CCI (TrimScrub)", "-a=convert -i \"%L\" -t -c -w"),
            ("07XbeInfo", "XBE Info", "-a=xbeinfo -i \"%L\" -w"),
            ("08Info", "Sector Info", "-a=info -i \"%L\" -w"),
            ("09Checksum", "Checksum (SHA256)", "-a=checksum -i \"%L\" -w"),
            ("10Extract", "Extract Files", "-a=extract -i \"%L\" -w"),
            ("11CompareSetFirst", "Compare - Set First", "-a=compare -f \"%L\""),
            ("12CompareFirstWith", "Compare - First With This", "-a=compare -s \"%L\" -c -w"),
        ];
        for (name, label, args) in file_menus {
            sub_menu(&files, name, label, &format!("\"{e}\" {args}"), &exe)?;
        }

        let (dirs, _) = root.create_subkey(format!("Directory\\shell\\{KEY_NAME}"))?;
        dirs.set_value("MUIVerb", &KEY_NAME)?;
        dirs.set_value("SubCommands", &"")?;
        dirs.set_value("Icon", &format!("{e},0"))?;
        dirs.set_value("Version", &rustypackx_core::VERSION)?;
        sub_menu(&dirs, "01PackToISO", "Pack To ISO", &format!("\"{e}\" -a=pack -i \"%1\" -o \"%1.iso\" -w"), &exe)?;
        sub_menu(&dirs, "02PackToCCI", "Pack To CCI", &format!("\"{e}\" -a=pack -i \"%1\" -o \"%1.cci\" -c -w"), &exe)?;
        Ok(())
    }
}

#[cfg(windows)]
fn run_elevated(
    parsed: &Parsed,
    action: &str,
    apply: fn() -> std::io::Result<()>,
    done: &str,
    failed: &str,
) -> ActionResult {
    if !imp::is_admin() {
        println!("This action requires administrator privileges.");
        println!("Attempting to elevate permissions...");
        let action_arg = format!("-a={action}");
        let mut args = vec![action_arg.as_str()];
        if parsed.flag("w") {
            args.push("-w");
        }
        if imp::restart_as_admin(&args) {
            return Ok(0);
        }
        println!("Error: Failed to elevate permissions. Please run this command as administrator.");
        return Ok(1);
    }
    match apply() {
        Ok(()) => {
            println!("{done}");
            Ok(0)
        }
        Err(e) => {
            println!("{failed} ({e})");
            Ok(1)
        }
    }
}

#[cfg(windows)]
pub fn register_action(parsed: &Parsed) -> ActionResult {
    run_elevated(parsed, "register", imp::register, "Context menu added.", "Failed to add context menu.")
}

#[cfg(windows)]
pub fn unregister_action(parsed: &Parsed) -> ActionResult {
    run_elevated(parsed, "unregister", imp::unregister, "Context menu removed.", "Failed to remove context menu.")
}

#[cfg(not(windows))]
pub fn register_action(_: &Parsed) -> ActionResult {
    println!("Register action is only available on Windows.");
    Ok(1)
}

#[cfg(not(windows))]
pub fn unregister_action(_: &Parsed) -> ActionResult {
    println!("Unregister action is only available on Windows.");
    Ok(1)
}
