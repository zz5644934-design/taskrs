//! Network bytes per process from the kernel's ETW provider. Needs elevation.

use std::collections::HashMap;
use std::sync::Mutex;

use windows::Win32::System::Diagnostics::Etw::*;
use windows::core::{GUID, PCWSTR, PWSTR};

use crate::system::wide;

/// Microsoft-Windows-Kernel-Network.
const PROVIDER: GUID = GUID::from_u128(0x7dd42a49_5329_4832_8dfd_43d979153a88);
const SESSION: &str = "taskrs-network";

static TRAFFIC: Mutex<Option<HashMap<u32, u64>>> = Mutex::new(None);

#[repr(C)]
struct Properties {
    base: EVENT_TRACE_PROPERTIES,
    name: [u16; 32],
}

fn properties() -> Properties {
    let mut result = Properties { base: Default::default(), name: [0; 32] };
    result.base.Wnode.BufferSize = size_of::<Properties>() as u32;
    result.base.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    result.base.Wnode.ClientContext = 1;
    result.base.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    result.base.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    result
}

/// Ends the session, which outlives the process that started it.
pub fn stop() {
    let name = wide(SESSION);
    let mut properties = properties();
    unsafe {
        let _ = ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            PCWSTR(name.as_ptr()),
            &mut properties.base,
            EVENT_TRACE_CONTROL_STOP,
        );
    }
}

unsafe extern "system" fn record(event: *mut EVENT_RECORD) {
    unsafe {
        let event = &*event;
        if event.EventHeader.ProviderId != PROVIDER || event.UserDataLength < 16 {
            return;
        }
        let id = event.EventHeader.EventDescriptor.Id;
        // TCP send and receive (10, 11) and UDP (42, 43), IPv6 is 16 higher.
        let v6 = matches!(id, 26 | 27 | 58 | 59);
        if !v6 && !matches!(id, 10 | 11 | 42 | 43) {
            return;
        }
        let data = std::slice::from_raw_parts(event.UserData as *const u8, event.UserDataLength as usize);
        let number = |at: usize| u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
        // Loopback traffic never reaches an adapter.
        let loopback = if v6 {
            data.len() >= 24 && data[8..23].iter().all(|&b| b == 0) && data[23] == 1
        } else {
            data[8] == 127
        };
        if loopback {
            return;
        }
        if let Ok(mut traffic) = TRAFFIC.lock() {
            if let Some(map) = traffic.as_mut() {
                *map.entry(number(0)).or_default() += number(4) as u64;
            }
        }
    }
}

pub struct Monitor {
    session: CONTROLTRACE_HANDLE,
}

impl Monitor {
    pub fn start() -> Option<Monitor> {
        let name = wide(SESSION);
        let mut session = CONTROLTRACE_HANDLE { Value: 0 };
        unsafe {
            let mut settings = properties();
            let mut status = StartTraceW(&mut session, PCWSTR(name.as_ptr()), &mut settings.base);
            // Left over from an instance that was killed.
            if status.0 == 183 {
                stop();
                settings = properties();
                status = StartTraceW(&mut session, PCWSTR(name.as_ptr()), &mut settings.base);
            }
            if status.is_err() {
                return None;
            }
        }
        *TRAFFIC.lock().ok()? = Some(HashMap::new());
        let monitor = Monitor { session };
        monitor.enable(true);
        std::thread::spawn(|| {
            let mut name = wide(SESSION);
            let mut log = EVENT_TRACE_LOGFILEW { LoggerName: PWSTR(name.as_mut_ptr()), ..Default::default() };
            log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
            log.Anonymous2.EventRecordCallback = Some(record);
            unsafe {
                let trace = OpenTraceW(&mut log);
                if trace.Value != u64::MAX {
                    // Returns when the session stops.
                    let _ = ProcessTrace(&[trace], None, None);
                    let _ = CloseTrace(trace);
                }
            }
        });
        Some(monitor)
    }

    /// Nothing is collected while disabled.
    pub fn enable(&self, on: bool) {
        unsafe {
            let code = if on { EVENT_CONTROL_CODE_ENABLE_PROVIDER } else { EVENT_CONTROL_CODE_DISABLE_PROVIDER };
            let _ = EnableTraceEx2(self.session, &PROVIDER, code.0, 4, 0, 0, 0, None);
        }
    }

    /// Bytes sent and received per process since the last call.
    pub fn take(&self) -> HashMap<u32, u64> {
        TRAFFIC.lock().ok().and_then(|mut t| t.as_mut().map(std::mem::take)).unwrap_or_default()
    }
}
