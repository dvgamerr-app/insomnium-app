use std::{
    cell::UnsafeCell,
    ffi::c_void,
    mem::{offset_of, size_of},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    time::{Duration, Instant},
};

use url::{Host, Url};
use windows::{
    Win32::{
        Foundation::{DNS_ERROR_RCODE_NAME_ERROR, DNS_INFO_NO_RECORDS, DNS_REQUEST_PENDING},
        NetworkManagement::Dns::{
            DNS_QUERY_CANCEL, DNS_QUERY_NO_HOSTS_FILE, DNS_QUERY_NO_MULTICAST, DNS_QUERY_NO_NETBT,
            DNS_QUERY_REQUEST, DNS_QUERY_REQUEST_VERSION1, DNS_QUERY_RESULT,
            DNS_QUERY_RESULTS_VERSION1, DNS_QUERY_TREAT_AS_FQDN, DNS_RECORDW, DNS_TXT_DATAW,
            DNS_TYPE_A, DNS_TYPE_AAAA, DNS_TYPE_TEXT, DNSREC_ANSWER, DNSREC_SECTION,
            DnsCancelQuery, DnsFree, DnsFreeRecordList, DnsQueryEx,
        },
    },
    core::{PCWSTR, PWSTR},
};

const MAX_PENDING: usize = 16;
const MAX_RECORDS: usize = 256;
const MAX_TXT_RECORDS: usize = 32;
const MAX_TXT_STRINGS: usize = 256;
const MAX_STRING_UNITS: usize = 255;
const MAX_RECORD_BYTES: usize = 16 * 1024;
const MAX_TXT_BYTES: usize = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(25);

type Reply = Result<Vec<String>, String>;

pub(super) fn service_config_txt(
    destination: &Url,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Reply {
    query_records(&query_name(destination)?, DNS_TYPE_TEXT.0, cancel, deadline)
}

pub(super) fn endpoint_ips(
    destination: &Url,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Vec<IpAddr>, String> {
    let name = format!("{}.", dns_host(destination)?);
    let (v6, v4) = std::thread::scope(|scope| {
        let v4 = scope.spawn(|| query_records(&name, DNS_TYPE_A.0, cancel, deadline));
        let v6 = query_records(&name, DNS_TYPE_AAAA.0, cancel, deadline);
        (
            v6,
            v4.join()
                .map_err(|_| "gRPC DNS address lookup worker stopped".to_string())
                .and_then(|result| result),
        )
    });
    remaining(cancel, deadline)?;
    let mut ips = Vec::new();
    for text in v6?.into_iter().chain(v4?) {
        let ip = text
            .parse::<IpAddr>()
            .map_err(|_| "Invalid gRPC DNS address record")?;
        if !ips.contains(&ip) {
            if ips.len() == 16 {
                return Err(
                    "gRPC DNS lookup returned more than 16 unique endpoint addresses".into(),
                );
            }
            ips.push(ip);
        }
    }
    Ok(ips)
}

fn query_records(name: &str, record_type: u16, cancel: &AtomicBool, deadline: Instant) -> Reply {
    remaining(cancel, deadline)?;
    let (sender, receiver) = mpsc::sync_channel(1);
    let query = Arc::new(PendingQuery {
        request: UnsafeCell::new(DNS_QUERY_REQUEST::default()),
        result: UnsafeCell::new(DNS_QUERY_RESULT {
            Version: DNS_QUERY_RESULTS_VERSION1.0,
            ..Default::default()
        }),
        cancel_handle: UnsafeCell::new(DNS_QUERY_CANCEL::default()),
        completed: AtomicBool::new(false),
        name: name.encode_utf16().chain(Some(0)).collect(),
        record_type,
        sender,
        _slot: Slot::acquire()?,
    });
    remaining(cancel, deadline)?;
    let context = Arc::into_raw(Arc::clone(&query));
    let flags = DNS_QUERY_TREAT_AS_FQDN.0
        | DNS_QUERY_NO_HOSTS_FILE.0
        | DNS_QUERY_NO_NETBT.0
        | DNS_QUERY_NO_MULTICAST.0;
    // Keep all native buffers alive in the Arc until the single OS completion callback.
    let status = unsafe {
        query.request.get().write(DNS_QUERY_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            QueryName: PCWSTR(query.name.as_ptr()),
            QueryType: record_type,
            QueryOptions: u64::from(flags),
            pQueryCompletionCallback: Some(completed),
            pQueryContext: context.cast_mut().cast(),
            ..Default::default()
        });
        DnsQueryEx(
            query.request.get(),
            query.result.get(),
            Some(query.cancel_handle.get()),
        )
    };
    if status != DNS_REQUEST_PENDING {
        // Synchronous completion does not invoke the callback, so reclaim its Arc here.
        unsafe { drop(Arc::from_raw(context)) };
        let records = unsafe { Records((*query.result.get()).pQueryRecords.cast()) };
        remaining(cancel, deadline)?;
        return records.reply(status, record_type);
    }

    let reply = wait_for_reply(&receiver, cancel, deadline);
    if !query.completed.load(Ordering::Acquire) {
        // Cancellation is asynchronous; the callback still owns its Arc and frees the records.
        unsafe { DnsCancelQuery(query.cancel_handle.get()) };
    }
    reply
}

fn query_name(destination: &Url) -> Result<String, String> {
    let name = format!("_grpc_config.{}.", dns_host(destination)?);
    if name.len() > 254 {
        return Err("gRPC DNS service config query name exceeds the DNS length limit".into());
    }
    Ok(name)
}

fn dns_host(destination: &Url) -> Result<&str, String> {
    let invalid = || "gRPC DNS lookup requires an absolute HTTP(S) hostname".to_string();
    if !matches!(destination.scheme(), "http" | "https")
        || !destination.username().is_empty()
        || destination.password().is_some()
        || destination.fragment().is_some()
    {
        return Err(invalid());
    }
    let Some(Host::Domain(host)) = destination.host() else {
        return Err(invalid());
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    if !host.contains('.')
        || host.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err(invalid());
    }
    if host.len() > 253 {
        return Err(invalid());
    }
    Ok(host)
}

fn remaining(cancel: &AtomicBool, deadline: Instant) -> Result<Duration, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("gRPC DNS lookup cancelled".into());
    }
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| "gRPC DNS lookup timed out".into())
}

fn wait_for_reply(receiver: &Receiver<Reply>, cancel: &AtomicBool, deadline: Instant) -> Reply {
    loop {
        let wait = remaining(cancel, deadline)?.min(POLL_INTERVAL);
        match receiver.recv_timeout(wait) {
            Ok(reply) => {
                remaining(cancel, deadline)?;
                return reply;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err("gRPC DNS lookup lost completion".into());
            }
        }
    }
}

static PENDING: AtomicUsize = AtomicUsize::new(0);

struct Slot;

impl Slot {
    fn acquire() -> Result<Self, String> {
        PENDING
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < MAX_PENDING).then_some(count + 1)
            })
            .map(|_| Self)
            .map_err(|_| "Too many pending gRPC DNS lookups".into())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        PENDING.fetch_sub(1, Ordering::Relaxed);
    }
}

struct PendingQuery {
    request: UnsafeCell<DNS_QUERY_REQUEST>,
    result: UnsafeCell<DNS_QUERY_RESULT>,
    cancel_handle: UnsafeCell<DNS_QUERY_CANCEL>,
    completed: AtomicBool,
    name: Vec<u16>,
    record_type: u16,
    sender: SyncSender<Reply>,
    _slot: Slot,
}

// The native cells are accessed only through DNS API calls and from the sole completion path.
unsafe impl Send for PendingQuery {}
unsafe impl Sync for PendingQuery {}

unsafe extern "system" fn completed(context: *const c_void, result: *mut DNS_QUERY_RESULT) {
    // DnsQueryEx calls this once for the reference transferred by Arc::into_raw.
    let query = unsafe { Arc::from_raw(context.cast::<PendingQuery>()) };
    query.completed.store(true, Ordering::Release);
    let reply = if let Some(result) = unsafe { result.as_ref() } {
        Records(result.pQueryRecords.cast()).reply(result.QueryStatus, query.record_type)
    } else {
        Err("gRPC DNS lookup returned no result".into())
    };
    let _ = query.sender.send(reply);
}

struct Records(*mut DNS_RECORDW);

impl Records {
    fn reply(&self, status: i32, record_type: u16) -> Reply {
        match status {
            0 => unsafe { answer_records(self.0, record_type) },
            DNS_INFO_NO_RECORDS => Ok(Vec::new()),
            status if status == DNS_ERROR_RCODE_NAME_ERROR.0 as i32 => Ok(Vec::new()),
            status => Err(format!("Windows DNS lookup failed (status {status})")),
        }
    }
}

impl Drop for Records {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { DnsFree(Some(self.0.cast()), DnsFreeRecordList) };
        }
    }
}

unsafe fn answer_records(mut record: *mut DNS_RECORDW, record_type: u16) -> Reply {
    let mut output = Vec::new();
    let mut total = 0;
    for _ in 0..MAX_RECORDS {
        if record.is_null() {
            return Ok(output);
        }
        unsafe {
            if (*record).wType == record_type
                && (*record).Flags.DW & DNSREC_SECTION == DNSREC_ANSWER
            {
                if output.len() >= MAX_TXT_RECORDS {
                    return Err("gRPC DNS response exceeds the TXT record limit".into());
                }
                let text = if record_type == DNS_TYPE_TEXT.0 {
                    txt_value(record)?
                } else {
                    address_value(record, record_type)?
                };
                total += text.len();
                if total > MAX_TXT_BYTES {
                    return Err("gRPC DNS response exceeds the TXT byte limit".into());
                }
                output.push(text);
            }
            record = (*record).pNext;
        }
    }
    if record.is_null() {
        Ok(output)
    } else {
        Err("gRPC DNS response exceeds the DNS record limit".into())
    }
}

unsafe fn address_value(record: *mut DNS_RECORDW, record_type: u16) -> Result<String, String> {
    unsafe {
        let length = (*record).wDataLength as usize;
        if record_type == DNS_TYPE_A.0 && length == 4 {
            return Ok(Ipv4Addr::from((*record).Data.A.IpAddress.to_ne_bytes()).to_string());
        }
        if record_type == DNS_TYPE_AAAA.0 && length == 16 {
            let octets = ptr::addr_of!((*record).Data.AAAA.Ip6Address)
                .cast::<[u8; 16]>()
                .read();
            return Ok(Ipv6Addr::from(octets).to_string());
        }
        Err("Invalid gRPC DNS address record length".into())
    }
}

unsafe fn txt_value(record: *mut DNS_RECORDW) -> Result<String, String> {
    unsafe {
        let length = (*record).wDataLength as usize;
        let offset = offset_of!(DNS_TXT_DATAW, pStringArray);
        if length < offset + size_of::<PWSTR>() {
            return Err("Invalid gRPC DNS TXT record length".into());
        }
        let txt = ptr::addr_of!((*record).Data.TXT);
        let count = (*txt).dwStringCount as usize;
        if count == 0 || count > MAX_TXT_STRINGS || length < offset + count * size_of::<PWSTR>() {
            return Err("Invalid gRPC DNS TXT string count".into());
        }
        // pStringArray is a C trailing array, though the binding declares one element.
        let strings = ptr::addr_of!((*txt).pStringArray).cast::<PWSTR>();
        let mut text = String::new();
        for index in 0..count {
            let wide = strings.add(index).read().0;
            if wide.is_null() {
                return Err("Invalid gRPC DNS TXT string".into());
            }
            let len = (0..=MAX_STRING_UNITS)
                .find(|index| wide.add(*index).read() == 0)
                .ok_or("gRPC DNS TXT string exceeds the size limit")?;
            let segment = String::from_utf16(std::slice::from_raw_parts(wide, len))
                .map_err(|_| "Invalid UTF-16 gRPC DNS TXT string")?;
            if text.len() + segment.len() > MAX_RECORD_BYTES {
                return Err("gRPC DNS TXT record exceeds 16 KiB".into());
            }
            text.push_str(&segment);
        }
        Ok(text)
    }
}
