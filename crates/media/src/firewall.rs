//! Read effective Windows Firewall policy before ICE opens a socket. Never change policy.
use anyhow::{Context, Result, anyhow, ensure};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::NetworkManagement::WindowsFirewall::{INetFwPolicy2, NetFwPolicy2};
use windows::Win32::System::{Com::*, Ole::*, Variant::*, Wmi::*};
use windows::core::{BSTR, PCWSTR, w};

pub fn check(program: &Path) -> Result<()> {
    let path = program.canonicalize().context("无法确定媒体程序路径")?;
    ensure!(path.is_file(), "媒体程序文件不存在");
    let path = path
        .to_str()
        .context("媒体程序路径无法识别")?
        .trim_start_matches(r"\\?\");
    let _com = Apartment::enter().context("无法初始化 Windows 策略读取组件")?;
    // Each COM object stays on this initialized thread and is released before CoUninitialize.
    let policy: INetFwPolicy2 =
        unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }
            .context("无法访问 Windows 防火墙服务")?;
    let active = unsafe { policy.CurrentProfileTypes() }.context("无法取得当前网络类型")? as u32;
    ensure!(
        active != 0 && active & !7 == 0,
        "无法识别当前 Windows 网络配置文件"
    );
    let wmi = Store::open().context("无法连接本机 Windows 有效防火墙策略库")?;
    // Both local queries are independent. Start them before consuming either result.
    let profiles = wmi.query("SELECT Name,Enabled,NotifyOnListen FROM MSFT_NetFirewallProfile")?;
    let apps = wmi.query(&format!(
        "SELECT InstanceID,Package FROM MSFT_NetApplicationFilter WHERE AppPath = '{}'",
        quoted(path)
    ));
    let profiles = collect(&profiles).context("无法读取有效防火墙配置文件")?;
    let mut seen = 0;
    let mut required = 0;
    for row in profiles {
        let bit = match text(&row, "Name")?.as_str() {
            "Domain" => 1,
            "Private" => 2,
            "Public" => 4,
            _ => continue,
        };
        if active & bit == 0 {
            continue;
        }
        seen |= bit;
        let enabled = number(&row, "Enabled")?;
        let notify = number(&row, "NotifyOnListen")?;
        ensure!(
            enabled <= 1 && notify <= 1,
            "当前网络的防火墙策略状态不明确"
        );
        if enabled == 1 && notify == 1 {
            required |= bit;
        }
    }
    ensure!(seen == active, "未能读取所有活动网络的有效策略");
    if required == 0 {
        return Ok(());
    }

    let apps = collect(&apps?).context("无法读取此程序的有效防火墙规则")?;
    let mut candidates = BTreeMap::new();
    for app in apps {
        if values(&app, "Package")?.is_empty() {
            candidates.insert(text(&app, "InstanceID")?, Coverage::default());
        }
    }
    if !candidates.is_empty() {
        wmi.read_filters(&mut candidates)
            .context("无法确认应用规则的有效范围")?;
    }
    let (mut tcp, mut udp) = (0, 0);
    for (id, candidate) in &candidates {
        let local_rule = candidate.allow
            && candidate.udp
            && !candidate.tcp
            && [
                ("DeskStream.Media.v1.Private.UDP.LocalSubnet", 2),
                ("DeskStream.Media.v1.Domain.UDP.LocalSubnet", 1),
            ]
            .iter()
            .any(|(name, mask)| id == *name && candidate.profiles == *mask);
        if candidate.local_only && !local_rule {
            continue;
        }
        if candidate.checked == ALL_FILTERS {
            if candidate.tcp {
                tcp |= candidate.profiles;
            }
            if candidate.udp {
                udp |= candidate.profiles;
            }
        }
    }
    ensure!(
        covered(required, tcp, udp),
        "该媒体程序在当前网络缺少完整的 Windows 防火墙入站决定。请使用当前版本安装程序完成网络配置，或由管理员为此程序配置规则后重试。"
    );
    Ok(())
}

fn covered(profiles: u32, tcp: u32, udp: u32) -> bool {
    profiles & tcp & udp == profiles
}

#[cfg(test)]
mod tests {
    use super::covered;
    #[test]
    fn both_transports_cover_each_notifying_active_profile() {
        let (private, public) = (2, 4);
        let active = private | public;
        assert!(!covered(active, active, public));
        assert!(!covered(active, private, active));
        assert!(!covered(active, private, public));
        assert!(covered(active, private | public, public | private));
        // A profile with notifications disabled is absent from the required mask.
        assert!(covered(private, private, private));
        assert!(covered(0, 0, 0));
    }
}

/// The read-only CLI also supports checking an older worker without executing it.
pub fn report(program: Option<&Path>) -> serde_json::Value {
    let start = Instant::now();
    let result = program
        .map(Path::to_owned)
        .map(Ok)
        .unwrap_or_else(std::env::current_exe)
        .map_err(anyhow::Error::from)
        .and_then(|path| check(&path));
    serde_json::json!({"type":"firewall_check","permit":result.is_ok(),"elapsed_ms":start.elapsed().as_millis(),
        "message":result.err().map(|e| format!("媒体连接已暂停。{e:#}")).unwrap_or_default()})
}

fn quoted(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

struct Apartment(bool);
impl Apartment {
    fn enter() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        hr.ok()?;
        Ok(Self(true))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Default)]
struct Coverage {
    checked: u8,
    profiles: u32,
    tcp: bool,
    udp: bool,
    allow: bool,
    local_only: bool,
}
const ALL_FILTERS: u8 = 0x7f;

/// NetSecurity's ActiveStore merges local, domain and generated firewall policy.
/// The WMI context selects the same store as Get-NetFirewallRule -PolicyStore ActiveStore.
struct Store {
    svc: IWbemServices,
    context: IWbemContext,
}
impl Store {
    fn open() -> Result<Self> {
        unsafe {
            let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
            let none = BSTR::default();
            let svc = locator.ConnectServer(
                &BSTR::from(r"ROOT\StandardCimv2"),
                &none,
                &none,
                &none,
                0,
                &none,
                None,
            )?;
            CoSetProxyBlanket(
                &svc,
                10,
                0,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_PKT_PRIVACY,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )?;
            let context: IWbemContext = CoCreateInstance(&WbemContext, None, CLSCTX_INPROC_SERVER)?;
            context.SetValue(w!("PolicyStore"), 0, &VARIANT::from("ActiveStore"))?;
            Ok(Self { svc, context })
        }
    }
    fn query(&self, query: &str) -> Result<IEnumWbemClassObject> {
        unsafe {
            let result = self
                .svc
                .ExecQuery(
                    &BSTR::from("WQL"),
                    &BSTR::from(query),
                    WBEM_FLAG_FORWARD_ONLY
                        | WBEM_FLAG_RETURN_IMMEDIATELY
                        | WBEM_FLAG_ENSURE_LOCATABLE,
                    &self.context,
                )
                .context("无法查询有效防火墙策略")?;
            CoSetProxyBlanket(
                &result,
                10,
                0,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_PKT_PRIVACY,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )?;
            Ok(result)
        }
    }
    fn rows(&self, query: &str) -> Result<Vec<IWbemClassObject>> {
        collect(&self.query(query)?)
    }

    fn read_filters(&self, candidates: &mut BTreeMap<String, Coverage>) -> Result<()> {
        let where_ids = candidates
            .keys()
            .map(|id| format!("InstanceID = '{}'", quoted(id)))
            .collect::<Vec<_>>()
            .join(" OR ");
        let rules = self.rows(&format!(
            "SELECT * FROM MSFT_NetFirewallRule WHERE {where_ids}"
        ))?;
        let mut pending = Vec::new();
        for row in rules {
            let id = text(&row, "InstanceID")?;
            let Some(c) = candidates.get_mut(&id) else {
                continue;
            };
            let mask = number(&row, "Profiles")?;
            c.profiles = if mask == 0 { 7 } else { mask & 7 };
            let action = number(&row, "Action")?;
            c.allow = action == 2;
            let enforced = values(&row, "EnforcementStatus")?;
            if number(&row, "Enabled")? != 1
                || number(&row, "Direction")? != 1
                || !matches!(action, 2 | 4)
                || number(&row, "PrimaryStatus")? != 1
                || enforced.is_empty()
                || !enforced.iter().all(|v| v == "1")
                || !empty(
                    &row,
                    &[
                        "Owner",
                        "PackageFamilyName",
                        "PolicyAppId",
                        "RemoteDynamicKeywordAddresses",
                        "Platforms",
                    ],
                )?
            {
                continue;
            }
            c.checked = 1;
            let path = text(&row, "__RELPATH")?;
            // A standard user can read a rule's associated filters. A class-wide
            // enumeration of port/security filters requires additional permissions.
            let query = self.query(&format!(
                "ASSOCIATORS OF {{{path}}} WHERE Role=GroupComponent"
            ))?;
            pending.push((id, query));
        }
        for (id, query) in pending {
            let c = candidates.get_mut(&id).unwrap();
            for row in collect(&query).context("无法读取该规则关联的筛选条件")? {
                let index = match text(&row, "__CLASS")?.as_str() {
                    "MSFT_NetProtocolPortFilter" => 1,
                    "MSFT_NetAddressFilter" => 2,
                    "MSFT_NetServiceFilter" => 3,
                    "MSFT_NetInterfaceFilter" => 4,
                    "MSFT_NetInterfaceTypeFilter" => 5,
                    "MSFT_NetNetworkLayerSecurityFilter" => 6,
                    _ => continue,
                };
                let applicable = match index {
                    1 => {
                        let protocol = text(&row, "Protocol")?.to_ascii_uppercase();
                        c.tcp = matches!(protocol.as_str(), "ANY" | "256" | "TCP" | "6");
                        c.udp = matches!(protocol.as_str(), "ANY" | "256" | "UDP" | "17");
                        number(&row, "DynamicTransport")? == 0
                            && empty(&row, &["LocalPort", "RemotePort"])?
                    }
                    2 => {
                        let remote = values(&row, "RemoteAddress")?;
                        c.local_only = !remote.is_empty();
                        empty(&row, &["LocalAddress"])?
                            && remote.iter().all(|v| {
                                v.eq_ignore_ascii_case("LocalSubnet") || v == "LS4" || v == "LS6"
                            })
                    }
                    3 => empty(&row, &["ServiceName"])?,
                    4 => empty(&row, &["InterfaceAlias"])?,
                    5 => values(&row, "InterfaceType")?.iter().all(|v| v == "0"),
                    6 => {
                        number(&row, "Authentication")? == 0
                            && number(&row, "Encryption")? == 0
                            && empty(&row, &["LocalUsers", "RemoteUsers", "RemoteMachines"])?
                    }
                    _ => unreachable!(),
                };
                if applicable {
                    c.checked |= 1 << index;
                }
            }
        }
        Ok(())
    }
}

fn collect(query: &IEnumWbemClassObject) -> Result<Vec<IWbemClassObject>> {
    let mut rows = Vec::new();
    loop {
        let mut row = [None];
        let mut count = 0;
        let hr = unsafe { query.Next(3000, &mut row, &mut count) };
        hr.ok()?;
        ensure!(hr.0 != WBEM_S_TIMEDOUT.0, "读取 Windows 防火墙策略超时");
        if count == 0 {
            break;
        }
        rows.push(row[0].take().context("策略结果为空")?);
    }
    Ok(rows)
}

fn read(row: &IWbemClassObject, key: &str) -> Result<VARIANT> {
    let mut value = VARIANT::default();
    let key = windows::core::HSTRING::from(key);
    unsafe { row.Get(&key, 0, &mut value, None, None)? };
    Ok(value)
}
fn number(row: &IWbemClassObject, key: &str) -> Result<u32> {
    Ok(u32::try_from(&read(row, key)?)?)
}
fn text(row: &IWbemClassObject, key: &str) -> Result<String> {
    Ok(BSTR::try_from(&read(row, key)?)?.to_string())
}
fn empty(row: &IWbemClassObject, keys: &[&str]) -> Result<bool> {
    for key in keys {
        if !values(row, key)?.is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// NetSecurity uses null, a string, or a one-dimensional SAFEARRAY for filter values.
fn values(row: &IWbemClassObject, key: &str) -> Result<Vec<String>> {
    let value = read(row, key)?;
    unsafe {
        let data = &value.Anonymous.Anonymous;
        let kind = data.vt;
        if kind == VT_NULL || kind == VT_EMPTY {
            return Ok(Vec::new());
        }
        if kind.0 & VT_ARRAY.0 == 0 {
            let text = BSTR::try_from(&value)?.to_string();
            return Ok(if text.is_empty() || text == "*" {
                Vec::new()
            } else {
                vec![text]
            });
        }
        let array = data.Anonymous.parray;
        ensure!(
            !array.is_null() && SafeArrayGetDim(array) == 1,
            "未知的防火墙筛选条件"
        );
        let mut result = Vec::new();
        for index in SafeArrayGetLBound(array, 1)?..=SafeArrayGetUBound(array, 1)? {
            let item = match VARENUM(kind.0 & !VT_ARRAY.0) {
                VT_BSTR => {
                    let mut out = BSTR::default();
                    SafeArrayGetElement(array, &index, (&raw mut out).cast())?;
                    out.to_string()
                }
                VT_I2 | VT_UI2 => {
                    let mut out = 0u16;
                    SafeArrayGetElement(array, &index, (&raw mut out).cast())?;
                    out.to_string()
                }
                VT_I4 | VT_UI4 => {
                    let mut out = 0u32;
                    SafeArrayGetElement(array, &index, (&raw mut out).cast())?;
                    out.to_string()
                }
                _ => return Err(anyhow!("未知的防火墙数组类型")),
            };
            if !item.is_empty() && item != "*" {
                result.push(item);
            }
        }
        Ok(result)
    }
}
