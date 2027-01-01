//! Validated, literal persistent display keys used by the launcher and
//! compositor. This type does not resolve hardware or grant VRR capability.
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VrrOutputKeys {
    keys: BTreeSet<String>,
}
impl VrrOutputKeys {
    pub fn from_keys(keys: &[String]) -> Result<Self, &'static str> {
        if keys.iter().any(|key| !valid_persistent_physical_key(key)) {
            return Err(
                "Invalid --vrr-output; expected an exact persistent physical edid: or port: display key",
            );
        }
        Ok(Self {
            keys: keys.iter().cloned().collect(),
        })
    }
    pub fn keys(&self) -> &BTreeSet<String> {
        &self.keys
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

fn valid_persistent_physical_key(key: &str) -> bool {
    if key.trim() != key || key.chars().any(char::is_control) || key.contains(['*', '?']) {
        return false;
    }
    // Source port_key has device_key/port_path. This is a literal saved
    // identity, not the connector's short name or a path lookup.
    let port = |value: &str| {
        value
            .rsplit_once('/')
            .is_some_and(|(device, path)| !device.is_empty() && !path.is_empty())
    };
    if let Some(value) = key.strip_prefix("port:") {
        return port(value);
    }
    let Some(value) = key.strip_prefix("edid:") else {
        return false;
    };
    let (digest, qualifier) = value
        .split_once('@')
        .map_or((value, None), |(digest, path)| (digest, Some(path)));
    // Source Edid::key is SHA256; duplicate monitors append the exact
    // current port key. Do not strip that qualifier or normalize case.
    digest.len() == 64
        && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        && qualifier.is_none_or(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_keeps_literal_persistent_keys_sorted_and_unique() {
        let digest = "Ab".repeat(32);
        let edid = format!("edid:{digest}");
        let qualified = format!("{edid}@/sys/devices/mock/DP-1");
        let literal = "port:/sys/devices/mock/DP-1;--login".to_owned();
        let selected = VrrOutputKeys::from_keys(&[
            literal.clone(),
            qualified.clone(),
            edid.clone(),
            literal.clone(),
        ])
        .unwrap();
        assert_eq!(
            selected.keys().iter().cloned().collect::<Vec<_>>(),
            [edid, qualified, literal]
        );
        assert!(VrrOutputKeys::default().is_empty());
        assert!(VrrOutputKeys::from_keys(&[]).unwrap().is_empty());
    }

    #[test]
    fn rejects_entire_selection_if_any_key_is_invalid() {
        let valid = "port:/sys/devices/mock/eDP-1".to_owned();
        for invalid in [
            "",
            "all",
            "auto",
            "DP-1",
            "virtual:card0/DP-1",
            "edid:bad",
            "port:DP-1",
            "port:/DP-1",
            "port:mock/",
            "port:*/DP-1",
            "port:mock/DP-?",
            " port:mock/DP-1",
            "port:mock/DP-1 ",
            "port:mock/DP-1\n",
        ] {
            assert_eq!(
                VrrOutputKeys::from_keys(&[valid.clone(), invalid.to_owned()]).unwrap_err(),
                "Invalid --vrr-output; expected an exact persistent physical edid: or port: display key",
                "{invalid:?}"
            );
        }
    }
}
