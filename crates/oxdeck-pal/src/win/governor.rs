use super::{Supervisor, WinJobContainer, focus, recovery::Lease};
use crate::{Governor, PalError, Result, SafetyInspector};
use oxdeck_core::check_executable;
use std::{
    collections::HashSet,
    mem::size_of,
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::Path,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, NTSTATUS},
        System::{
            JobObjects::*,
            ProcessStatus::{
                EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
                PROCESS_MEMORY_COUNTERS_EX2,
            },
            SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::*,
        },
    },
    core::{BOOL, PWSTR},
};

#[derive(Default)]
pub(super) struct Policy {
    measurement: Option<Sample>,
    lease: Option<Lease>,
    throttled: HashSet<usize>,
    pub(super) frozen: bool,
    previous: Option<Sample>,
    latest: Option<Sample>,
}

#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    writes: u64,
    cpu: i64,
}

impl Sample {
    fn idle_since(self, old: Self) -> bool {
        let seconds = self.at.duration_since(old.at).as_secs_f64();
        // Job CPU time is in 100 ns units. Require <1% of one core and <64 KiB/s.
        seconds >= 0.5
            && self.writes >= old.writes
            && self.cpu >= old.cpu
            && ((self.writes - old.writes) as f64) < 65536. * seconds
            && ((self.cpu - old.cpu) as f64) < 100_000. * seconds
    }
}

// Private NT class 18. The two final DWORDs are the high/low wake filters.
#[repr(C)]
struct FreezeInfo {
    flags: u32,
    freeze: u8,
    swap: u8,
    reserved: [u8; 2],
    filters: [u32; 2],
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSetInformationJobObject(
        job: HANDLE,
        class: i32,
        info: *const FreezeInfo,
        size: u32,
    ) -> NTSTATUS;
}

fn set_frozen(job: HANDLE, freeze: bool) -> Result<()> {
    let info = FreezeInfo {
        flags: 1,
        freeze: u8::from(freeze),
        swap: 0,
        reserved: [0; 2],
        filters: [0; 2],
    };
    // SAFETY: class 18 receives the complete initialized 16-byte C layout. Only the
    // FreezeOperation bit is set. The job is held open by the caller for this call.
    unsafe { NtSetInformationJobObject(job, 18, &info, size_of::<FreezeInfo>() as u32).ok()? };
    Ok(())
}

fn schedule(handle: HANDLE, eco: bool) -> Result<()> {
    let mask = if eco {
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED
    } else {
        0
    };
    let power = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: mask,
        StateMask: mask,
    };
    let priority = if eco {
        BELOW_NORMAL_PRIORITY_CLASS
    } else {
        NORMAL_PRIORITY_CLASS
    };
    // SAFETY: handle is an owned, membership-checked process handle with SET_INFORMATION.
    let class = unsafe { SetPriorityClass(handle, priority) };
    // SAFETY: the versioned structure matches ProcessPowerThrottling and spans the given size.
    let qos = unsafe {
        SetProcessInformation(
            handle,
            ProcessPowerThrottling,
            (&raw const power).cast(),
            size_of_val(&power) as u32,
        )
    };
    class?;
    qos?;
    Ok(())
}

impl WinJobContainer {
    fn member(
        &self,
        pid: usize,
        access: PROCESS_ACCESS_RIGHTS,
        apply: impl FnOnce(HANDLE) -> Result<()>,
    ) -> Result<()> {
        // SAFETY: OpenProcess accepts a numeric PID, which may have exited since enumeration.
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | access,
                false,
                pid as u32,
            )?
        };
        // SAFETY: a successful OpenProcess creates a new, uniquely owned handle.
        let _owned = unsafe { OwnedHandle::from_raw_handle(raw.0) };
        let mut inside = BOOL(0);
        // SAFETY: both handles are live. Recheck against PID reuse before modifying anything.
        unsafe { IsProcessInJob(raw, Some(self.handle()), &mut inside)? };
        if !inside.as_bool() {
            return Err(PalError::Policy("Job membership changed"));
        }
        let mut name = [0u16; 32768];
        let mut len = name.len() as u32;
        // SAFETY: the writable buffer contains len UTF-16 code units.
        unsafe {
            QueryFullProcessImageNameW(raw, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut len)?
        };
        check_executable(Path::new(&String::from_utf16_lossy(&name[..len as usize])))?;
        apply(raw)
    }

    fn schedule_members(&mut self, eco: bool) -> Result<()> {
        let pids = self.pids()?;
        self.policy.throttled.retain(|pid| pids.contains(pid));
        let mut failure = None;
        for pid in pids {
            if eco && !self.policy.throttled.insert(pid) {
                continue;
            }
            match self.member(pid, PROCESS_SET_INFORMATION, |h| schedule(h, eco)) {
                Ok(()) => {}
                Err(e) => {
                    self.policy.throttled.remove(&pid);
                    failure.get_or_insert(e);
                }
            }
        }
        if !eco {
            self.policy.throttled.clear();
        }
        failure.map_or(Ok(()), Err)
    }

    pub(super) fn rescue(mut self) {
        // Parent may have died between the NT call and updating its state.
        for _ in 0..3 {
            if set_frozen(self.handle(), false).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        if let Err(e) = self.schedule_members(false) {
            eprintln!("Recovery: {e}");
        }
        if let Ok(pids) = self.pids() {
            super::dock::unpark(&pids);
        }
    }

    fn counters(&self) -> Result<Sample> {
        let mut info = JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION::default();
        // SAFETY: class, size, and initialized writable structure agree.
        unsafe {
            QueryInformationJobObject(
                Some(self.handle()),
                JobObjectBasicAndIoAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION>() as u32,
                None,
            )?;
        }
        Ok(Sample {
            at: Instant::now(),
            writes: info.IoInfo.WriteTransferCount,
            cpu: info
                .BasicInfo
                .TotalUserTime
                .saturating_add(info.BasicInfo.TotalKernelTime),
        })
    }
}

impl crate::TelemetryProvider for WinJobContainer {
    fn sample(&mut self) -> Result<oxdeck_core::TelemetrySnapshot> {
        let current = self.counters()?;
        let previous = self.policy.measurement.replace(current);
        let pids = self.pids()?;
        let mut ram_bytes = 0u64;
        for &pid in &pids {
            self.member(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, |h| {
                // Browsers share most pages between processes. Private pages are what
                // closing the app would free, and what Task Manager shows.
                let mut info = PROCESS_MEMORY_COUNTERS_EX2::default();
                let size = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
                // SAFETY: h is a verified job member with query/read rights. info spans size
                // bytes and starts with the basic counters.
                let private = unsafe { GetProcessMemoryInfo(h, (&raw mut info).cast(), size) };
                let mut bytes = info.PrivateWorkingSetSize;
                if private.is_err() {
                    // Windows 10 before 22H2 only knows the basic structure.
                    let mut info = PROCESS_MEMORY_COUNTERS::default();
                    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
                    // SAFETY: as above, for the basic structure.
                    unsafe { GetProcessMemoryInfo(h, &mut info, size)? };
                    bytes = info.WorkingSetSize;
                }
                ram_bytes = ram_bytes.saturating_add(bytes as u64);
                Ok(())
            })?;
        }
        let cpu_percent = previous.map_or(0., |old| {
            let seconds = current.at.duration_since(old.at).as_secs_f64();
            (current.cpu.saturating_sub(old.cpu).max(0) as f64 / 100_000. / seconds.max(0.001))
                as f32
        });
        Ok(oxdeck_core::TelemetrySnapshot {
            ram_bytes,
            cpu_percent,
            process_count: pids.len() as u32,
            is_audio_active: super::audio::active(&pids).unwrap_or(true),
        })
    }
}

impl SafetyInspector for WinJobContainer {
    fn sample_activity(&mut self) -> Result<()> {
        let sample = self.counters()?;
        self.policy.previous = self.policy.latest.replace(sample);
        Ok(())
    }

    fn safe_to_freeze(&self) -> Result<bool> {
        let now = self.counters()?;
        let Some(latest) = self.policy.latest else {
            return Ok(false);
        };
        let age = now.at.duration_since(latest.at);
        if age > Duration::from_secs(4) {
            return Ok(false);
        }
        let baseline = if age >= Duration::from_millis(500) {
            Some(latest)
        } else {
            self.policy.previous
        };
        if !baseline.is_some_and(|old| {
            now.idle_since(old) && now.at.duration_since(old.at) <= Duration::from_secs(5)
        }) {
            return Ok(false);
        }
        let pids = self.pids()?;
        if pids.is_empty() || pids.iter().any(|pid| !self.policy.throttled.contains(pid)) {
            return Ok(false);
        }
        if super::audio::active(&pids)? {
            return Ok(false);
        }
        let front = focus::foreground();
        Ok(front != 0 && !pids.contains(&(front as usize)))
    }
}

impl Governor for WinJobContainer {
    const CAN_FREEZE: bool = true;
    fn contains_pid(&self, pid: u32) -> Result<bool> {
        // The process is shared with windows Oxdeck does not own, so compare windows.
        if let Some(id) = self.claimed {
            return Ok(super::dock::in_front(id));
        }
        Ok(self.pids()?.contains(&(pid as usize)))
    }

    fn background(&mut self, supervisor: &mut Supervisor) -> Result<()> {
        if self.policy.lease.is_none() {
            self.policy.lease = Some(supervisor.arm(self.id)?);
        }
        if !self.recovery_alive() {
            return Err(PalError::Policy("Recovery process exited"));
        }
        self.schedule_members(true)
    }

    fn activate(&mut self) -> Result<()> {
        if self.policy.frozen {
            set_frozen(self.handle(), false)?;
            self.policy.frozen = false;
        }
        if self.policy.lease.is_some() {
            self.schedule_members(false)?;
            if let Some(lease) = self.policy.lease.take() {
                lease.disarm();
            }
        }
        Ok(())
    }

    fn freeze(&mut self) -> Result<()> {
        if !self.policy.lease.as_ref().is_some_and(Lease::alive) || !self.safe_to_freeze()? {
            return Err(PalError::Policy(
                "Suspension blocked by current activity or missing recovery",
            ));
        }
        set_frozen(self.handle(), true)?;
        self.policy.frozen = true;
        // If the watchdog exited while the native call was in flight, undo immediately.
        if !self.recovery_alive() {
            self.activate()?;
            return Err(PalError::Policy("Lost recovery during suspension"));
        }
        Ok(())
    }

    fn reclaim(&self) -> Result<()> {
        if !self.policy.frozen {
            return Err(PalError::Policy("Only frozen jobs may be trimmed"));
        }
        for pid in self.pids()? {
            self.member(pid, PROCESS_SET_QUOTA, |h| {
                // SAFETY: the verified process belongs to this suspended job and grants SET_QUOTA.
                unsafe { EmptyWorkingSet(h)? };
                Ok(())
            })?;
        }
        Ok(())
    }

    fn memory_load() -> Result<u8> {
        let mut info = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: the initialized size matches the writable MEMORYSTATUSEX buffer.
        unsafe { GlobalMemoryStatusEx(&mut info)? };
        Ok(info.dwMemoryLoad.min(100) as u8)
    }

    fn recovery_alive(&self) -> bool {
        self.policy.lease.as_ref().is_none_or(Lease::alive)
    }
}
