use serde_json::Value;

pub(super) fn duration(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub(super) fn path_label(stats: &Value) -> &'static str {
    match stats.get("ice_path").unwrap_or(&stats["path"]).as_str() {
        Some("lan") => "局域网直连",
        Some("direct") => "直连",
        Some("relay") => "TURN 中继",
        _ if stats["path"].is_string() => "ICE 已连接",
        _ => "正在协商",
    }
}

/// Eight compact rows for the local video overlay. Missing samples have no numeric value.
pub(super) fn readout(stats: &Value, seconds: u64) -> String {
    let value = |key: &str| stats[key].as_f64().filter(|v| v.is_finite() && *v >= 0.);
    let unavailable = || "—".to_owned();
    let route = path_label(stats);
    let route = match stats["ice_protocol"].as_str() {
        Some(protocol @ ("UDP" | "TCP" | "TLS")) => format!("{protocol} · {route}"),
        _ => route.to_owned(),
    };
    let fps = value("fps");
    let rate = value("video_kbps").map_or_else(unavailable, |k| {
        if k < 1000. {
            format!("{k:.1} Kbps")
        } else {
            format!("{:.1} Mbps", k / 1000.)
        }
    });
    let rtt = value("rtt_ms").map_or_else(unavailable, |ms| format!("{ms:.0} ms"));
    let frame = fps
        .filter(|f| *f > 0.)
        .map_or_else(unavailable, |f| format!("{:.0} ms", 1000. / f));
    let loss = value("video_loss_pct").map_or_else(unavailable, |loss| format!("{loss:.1}%"));
    let size = match (stats["width"].as_u64(), stats["height"].as_u64()) {
        (Some(w), Some(h)) if w > 0 && h > 0 => format!("{w} × {h}"),
        _ => unavailable(),
    };
    [
        duration(seconds),
        route,
        fps.map_or_else(unavailable, |f| format!("{f:.0} fps")),
        rate,
        format!("RTT  {rtt}"),
        format!("帧间隔  {frame}"),
        format!("丢包  {loss}"),
        size,
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn labels_measured_receive_values_independently_of_requested_quality() {
        let s = json!({"ice_path":"direct","ice_protocol":"UDP","fps":32.,"kbps":30000.,
            "video_kbps":345.6,"rtt_ms":2.,"video_loss_pct":0.,"width":3840,"height":2160});
        assert_eq!(
            readout(&s, 832),
            "00:13:52\nUDP · 直连\n32 fps\n345.6 Kbps\nRTT  2 ms\n帧间隔  31 ms\n丢包  0.0%\n3840 × 2160"
        );
        let s = json!({"ice_path":"relay","ice_protocol":"TCP","fps":0,"video_kbps":14000.});
        let text = readout(&s, 3600);
        assert!(text.contains("01:00:00\nTCP · TURN 中继\n0 fps\n14.0 Mbps"));
        assert!(text.contains("帧间隔  —\n丢包  —"));
        assert!(readout(&json!({"path":"direct","ice_path":null}), 0).contains("ICE 已连接"));
    }
}
