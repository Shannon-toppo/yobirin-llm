//! `llama-server --list-devices` と `nvidia-smi` の出力の読み取り。

use yobirin_core::engine::{Backend, Device};

/// `--list-devices` の出力から、デバイスの一覧を読む。
///
/// 行の形式（ビルド b8826 / b13083 で確認）:
/// ```text
/// Available devices:
///   CUDA0: NVIDIA GeForce RTX 4070 Ti (12281 MiB, 11056 MiB free)
///   Vulkan1: AMD Radeon(TM) Graphics (16171 MiB, 15362 MiB free)
/// ```
pub fn parse_list_devices(output: &str) -> Vec<Device> {
    output.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<Device> {
    let line = line.trim();
    let (id, rest) = line.split_once(": ")?;
    let prefix = id.trim_end_matches(|c: char| c.is_ascii_digit());
    if prefix.is_empty() || prefix.len() == id.len() || !prefix.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let rest = rest.strip_suffix(')')?;
    let open = rest.rfind(" (")?;
    let (name, mem) = (&rest[..open], &rest[open + 2..]);
    let total = mem.split_once(" MiB")?.0.trim().parse::<u64>().ok()?;
    let backend = match prefix {
        "CUDA" => Backend::Cuda,
        "Vulkan" => Backend::Vulkan,
        _ => Backend::Other,
    };
    Some(Device {
        id: id.to_string(),
        name: name.trim().to_string(),
        uuid: None,
        vram_mib: total,
        backend,
    })
}

/// `nvidia-smi --query-gpu=index,name,uuid --format=csv,noheader` の 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmiGpu {
    pub index: u32,
    pub name: String,
    pub uuid: String,
}

pub fn parse_nvidia_smi(output: &str) -> Vec<SmiGpu> {
    output
        .lines()
        .filter_map(|l| {
            let mut it = l.split(',').map(str::trim);
            let index = it.next()?.parse().ok()?;
            let name = it.next()?.to_string();
            let uuid = it.next()?.to_string();
            uuid.starts_with("GPU-").then_some(SmiGpu { index, name, uuid })
        })
        .collect()
}

/// CUDA のデバイスに UUID を付ける。
///
/// `--list-devices` は `CUDA_DEVICE_ORDER=PCI_BUS_ID` を付けて実行するので、
/// `CUDA<n>` の n は nvidia-smi の index（PCI バス順）と一致する。念のため名前も照合する。
pub fn attach_uuids(devices: &mut [Device], smi: &[SmiGpu]) {
    for d in devices.iter_mut().filter(|d| d.backend == Backend::Cuda) {
        let n: Option<u32> = d.id.trim_start_matches("CUDA").parse().ok();
        d.uuid = n
            .and_then(|n| smi.iter().find(|g| g.index == n && g.name == d.name))
            .map(|g| g.uuid.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUDA_OUT: &str = "load_backend: loaded CUDA backend from C:\\x\\ggml-cuda.dll\r\nAvailable devices:\r\n  CUDA0: NVIDIA GeForce RTX 4070 Ti (12281 MiB, 11056 MiB free)\r\n  CUDA1: NVIDIA GeForce RTX 3070 (8191 MiB, 7114 MiB free)\r\n";
    const VK_OUT: &str = "Available devices:\n  Vulkan0: NVIDIA GeForce RTX 4070 Ti (11994 MiB, 11226 MiB free)\n  Vulkan1: AMD Radeon(TM) Graphics (16171 MiB, 15362 MiB free)\n  Vulkan2: NVIDIA GeForce RTX 3070 (8232 MiB, 7463 MiB free)\n";
    const SMI: &str = "0, NVIDIA GeForce RTX 4070 Ti, GPU-e8c17509-3a8e-db0b-d98b-12a53d8c1a53\n1, NVIDIA GeForce RTX 3070, GPU-ba58b1cf-9022-8d14-3a45-1d2517d519a3\n";

    #[test]
    fn parses_cuda_and_attaches_uuid() {
        let mut d = parse_list_devices(CUDA_OUT);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].id.as_str(), d[0].name.as_str(), d[0].vram_mib), ("CUDA0", "NVIDIA GeForce RTX 4070 Ti", 12281));
        assert_eq!(d[1].backend, Backend::Cuda);
        attach_uuids(&mut d, &parse_nvidia_smi(SMI));
        assert_eq!(d[1].uuid.as_deref(), Some("GPU-ba58b1cf-9022-8d14-3a45-1d2517d519a3"));
        assert_eq!(d[0].label(), "RTX 4070 Ti (12 GB)");
    }

    #[test]
    fn parses_vulkan_with_parentheses_in_name() {
        let d = parse_list_devices(VK_OUT);
        assert_eq!(d.len(), 3);
        assert_eq!(d[1].name, "AMD Radeon(TM) Graphics");
        assert_eq!(d[2].id, "Vulkan2");
        assert!(d.iter().all(|x| x.backend == Backend::Vulkan));
    }

    #[test]
    fn ignores_noise_and_mismatched_uuid() {
        assert!(parse_list_devices("main: exiting\nfoo: bar (baz)\n").is_empty());
        let mut d = parse_list_devices(CUDA_OUT);
        attach_uuids(&mut d, &parse_nvidia_smi("0, Other GPU, GPU-x\n"));
        assert!(d[0].uuid.is_none(), "名前が違えば UUID を付けない");
    }
}
