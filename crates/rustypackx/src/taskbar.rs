//! Progress on the app's taskbar button (Windows); a no-op elsewhere.

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TaskbarState {
    None,
    /// Working out how much there is to do.
    Busy,
    Progress(f32),
    /// Finished or stopped with failures (shown red).
    Error(f32),
}

#[cfg(windows)]
pub struct Taskbar {
    list: Option<windows::Win32::UI::Shell::ITaskbarList3>,
    hwnd: windows::Win32::Foundation::HWND,
    last: TaskbarState,
}

#[cfg(windows)]
impl Taskbar {
    pub fn new(handle: &impl raw_window_handle::HasWindowHandle) -> Self {
        use raw_window_handle::RawWindowHandle;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        };
        use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};

        let hwnd = match handle.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => HWND(h.hwnd.get() as *mut _),
            _ => HWND(std::ptr::null_mut()),
        };
        let list = (!hwnd.is_invalid())
            .then(|| unsafe {
                // Already initialised by the windowing layer in most cases; the result does not matter.
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let list: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()?;
                list.HrInit().ok()?;
                Some(list)
            })
            .flatten();
        Self { list, hwnd, last: TaskbarState::None }
    }

    pub fn set(&mut self, state: TaskbarState) {
        use windows::Win32::UI::Shell::{TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL};
        if state == self.last {
            return;
        }
        let Some(list) = &self.list else { return };
        let (flag, value) = match state {
            TaskbarState::None => (TBPF_NOPROGRESS, None),
            TaskbarState::Busy => (TBPF_INDETERMINATE, None),
            TaskbarState::Progress(v) => (TBPF_NORMAL, Some(v)),
            TaskbarState::Error(v) => (TBPF_ERROR, Some(v)),
        };
        unsafe {
            if std::mem::discriminant(&state) != std::mem::discriminant(&self.last) {
                let _ = list.SetProgressState(self.hwnd, flag);
            }
            if let Some(v) = value {
                let _ = list.SetProgressValue(self.hwnd, (v.clamp(0.0, 1.0) * 1000.0) as u64, 1000);
            }
        }
        self.last = state;
    }
}

#[cfg(not(windows))]
pub struct Taskbar;

#[cfg(not(windows))]
impl Taskbar {
    pub fn new(_handle: &impl raw_window_handle::HasWindowHandle) -> Self {
        Self
    }

    pub fn set(&mut self, _state: TaskbarState) {}
}
