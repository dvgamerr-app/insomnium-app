use serde_json::{Value, json};
use windows::{
    Wdk::System::{SystemInformation::*, SystemServices::RtlGetVersion},
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::TOKEN_QUERY,
        System::{
            Power::{CallNtPowerInformation, PROCESSOR_POWER_INFORMATION, ProcessorInformation},
            Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
            SystemInformation::*,
            Threading::{
                ALL_PROCESSOR_GROUPS, GetActiveProcessorCount, GetCurrentProcess, OpenProcessToken,
            },
            WindowsProgramming::GetUserNameW,
        },
        UI::Shell::GetUserProfileDirectoryW,
    },
    core::{PCWSTR, PWSTR},
};

pub(crate) fn snapshot(function: &str) -> Result<String, String> {
    let value = match function {
        "arch" => Value::String(architecture(std::env::consts::ARCH)?.into()),
        "platform" => Value::String("win32".into()),
        "freemem" => {
            let mut memory = MEMORYSTATUSEX {
                dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            unsafe { GlobalMemoryStatusEx(&mut memory) }
                .map_err(|_| "Cannot read Windows available memory")?;
            json!(memory.ullAvailPhys)
        }
        "release" => {
            let mut version = OSVERSIONINFOW {
                dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
                ..Default::default()
            };
            unsafe { RtlGetVersion(&mut version) }
                .ok()
                .map_err(|_| "Cannot read Windows version")?;
            json!(format!(
                "{}.{}.{}",
                version.dwMajorVersion, version.dwMinorVersion, version.dwBuildNumber
            ))
        }
        "hostname" => {
            let mut buffer = [0u16; 256];
            let mut length = buffer.len() as u32;
            unsafe {
                GetComputerNameExW(
                    ComputerNameDnsHostname,
                    Some(PWSTR(buffer.as_mut_ptr())),
                    &mut length,
                )
            }
            .map_err(|_| "Cannot read Windows hostname")?;
            json!(wide(&buffer, length as usize)?)
        }
        "userInfo" => user_info()?,
        "cpus" => cpus()?,
        _ => return Err("Unsupported OS snapshot function".into()),
    };
    Ok(match value {
        Value::String(text) => text,
        value => value.to_string(),
    })
}

fn architecture(arch: &str) -> Result<&'static str, String> {
    match arch {
        "x86_64" => Ok("x64"),
        "x86" => Ok("ia32"),
        "aarch64" => Ok("arm64"),
        "arm" => Ok("arm"),
        _ => Err("Unsupported Windows process architecture".into()),
    }
}

fn wide(buffer: &[u16], length: usize) -> Result<String, String> {
    let value = buffer
        .get(..length)
        .ok_or("Windows metadata exceeded its buffer")?;
    let end = value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len());
    String::from_utf16(&value[..end]).map_err(|_| "Windows metadata is not valid Unicode".into())
}

fn user_info() -> Result<Value, String> {
    let mut username = [0u16; 257];
    let mut length = username.len() as u32;
    unsafe { GetUserNameW(Some(PWSTR(username.as_mut_ptr())), &mut length) }
        .map_err(|_| "Cannot read Windows account name")?;
    let username = wide(&username, length as usize)?;
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(|_| "Cannot read Windows profile token")?;
    let result = (|| {
        let mut home = vec![0u16; 32768];
        let mut length = home.len() as u32;
        unsafe { GetUserProfileDirectoryW(token, Some(PWSTR(home.as_mut_ptr())), &mut length) }
            .map_err(|_| "Cannot read Windows profile directory")?;
        Ok(
            json!({"uid":-1,"gid":-1,"username":username,"homedir":wide(&home,length as usize)?,"shell":null}),
        )
    })();
    let closed = unsafe { CloseHandle(token) }.map_err(|_| "Cannot close Windows profile token");
    match (result, closed) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), _) => Err(error),
        (_, Err(error)) => Err(error.into()),
    }
}

// NT's per-processor counters are 100 ns ticks; kernel time includes idle time.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CpuTimes {
    idle: i64,
    kernel: i64,
    user: i64,
    dpc: i64,
    interrupt: i64,
    interrupt_count: u32,
}

fn cpu_value(model: String, speed: u32, times: CpuTimes) -> Result<Value, String> {
    if [
        times.idle,
        times.kernel,
        times.user,
        times.dpc,
        times.interrupt,
    ]
    .iter()
    .any(|value| *value < 0)
        || times.kernel < times.idle
    {
        return Err("Windows returned inconsistent processor counters".into());
    }
    Ok(json!({"model":model,"speed":speed,"times":{
        "user":times.user / 10000,"nice":0,"sys":(times.kernel-times.idle)/10000,
        "idle":times.idle/10000,"irq":times.interrupt/10000
    }}))
}

fn cpus() -> Result<Value, String> {
    let count = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) } as usize;
    if count == 0 || count > 4096 {
        return Err("Windows processor count is outside snapshot limits".into());
    }
    let mut times = vec![CpuTimes::default(); count];
    let bytes = u32::try_from(std::mem::size_of_val(times.as_slice()))
        .map_err(|_| "Processor snapshot exceeds limits")?;
    let mut returned = 0u32;
    unsafe {
        NtQuerySystemInformation(
            SystemProcessorPerformanceInformation,
            times.as_mut_ptr().cast(),
            bytes,
            &mut returned,
        )
    }
    .ok()
    .map_err(|_| "Cannot read Windows processor counters")?;
    if returned != bytes {
        return Err("Windows processor topology changed during snapshot".into());
    }
    let mut powers = vec![PROCESSOR_POWER_INFORMATION::default(); count];
    unsafe {
        CallNtPowerInformation(
            ProcessorInformation,
            None,
            0,
            Some(powers.as_mut_ptr().cast()),
            std::mem::size_of_val(powers.as_slice()) as u32,
        )
    }
    .ok()
    .map_err(|_| "Cannot read Windows processor speed")?;
    let mut result = Vec::with_capacity(count);
    for (index, (time, power)) in times.into_iter().zip(powers).enumerate() {
        if power.Number as usize != index {
            return Err("Windows processor topology changed during snapshot".into());
        }
        let key: Vec<u16> = format!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\{index}\0")
            .encode_utf16()
            .collect();
        let name: Vec<u16> = "ProcessorNameString\0".encode_utf16().collect();
        let mut buffer = [0u16; 1024];
        let mut bytes = std::mem::size_of_val(&buffer) as u32;
        unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        }
        .ok()
        .map_err(|_| "Cannot read Windows processor model")?;
        if bytes % 2 != 0 {
            return Err("Windows processor model has invalid encoding".into());
        }
        result.push(cpu_value(
            wide(&buffer, bytes as usize / 2)?.trim().into(),
            power.MaxMhz,
            time,
        )?);
    }
    Ok(Value::Array(result))
}
