//! Every `VkDeviceMemory` this process holds, by device and kind — the
//! book a VRAM leak is read from. This crate's own allocations go through
//! [`allocate`] and [`free`]; a program allocating on its own does the same,
//! and may [`relabel`] memory once it knows what it's for.
//!
//! What it can't see: memory a driver allocates for itself (pipelines,
//! descriptor pools, swapchain images). Compare [`snapshot`] with the
//! driver's own count (VK_EXT_memory_budget) to tell the two apart.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use ash::vk;
use ash::vk::Handle as _;

struct Entry {
    device: u64,
    kind: &'static str,
    size: u64,
    born: Instant,
}

static BOOK: Mutex<Option<HashMap<(u64, u64), Entry>>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut HashMap<(u64, u64), Entry>) -> R) -> R {
    let mut g = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(HashMap::new))
}

/// `vkAllocateMemory`, entered in the book as `kind`.
///
/// # Safety
/// As `ash::Device::allocate_memory`.
pub unsafe fn allocate(
    device: &ash::Device,
    info: &vk::MemoryAllocateInfo,
    kind: &'static str,
) -> Result<vk::DeviceMemory, vk::Result> {
    let mem = unsafe { device.allocate_memory(info, None) }?;
    record(device.handle(), mem, info.allocation_size, kind);
    Ok(mem)
}

/// `vkFreeMemory`, struck from the book.
///
/// # Safety
/// As `ash::Device::free_memory`.
pub unsafe fn free(device: &ash::Device, mem: vk::DeviceMemory) {
    forget(device.handle(), mem);
    unsafe { device.free_memory(mem, None) };
}

/// Enter memory allocated without [`allocate`].
pub fn record(device: vk::Device, mem: vk::DeviceMemory, size: u64, kind: &'static str) {
    if mem == vk::DeviceMemory::null() {
        return;
    }
    with(|b| {
        b.insert(
            (device.as_raw(), mem.as_raw()),
            Entry {
                device: device.as_raw(),
                kind,
                size,
                born: Instant::now(),
            },
        )
    });
}

/// Strike memory freed without [`free`].
pub fn forget(device: vk::Device, mem: vk::DeviceMemory) {
    with(|b| b.remove(&(device.as_raw(), mem.as_raw())));
}

/// Say what memory is for, once the owner knows (a render target, an
/// imported client buffer) — allocation sites only know the shape.
pub fn relabel(device: vk::Device, mem: vk::DeviceMemory, kind: &'static str) {
    with(|b| {
        if let Some(e) = b.get_mut(&(device.as_raw(), mem.as_raw())) {
            e.kind = kind;
        }
    });
}

/// One kind's holdings on one device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub kind: &'static str,
    pub count: usize,
    pub bytes: u64,
    /// Of those, the ones older than [`OLD`]: what a leak looks like — a
    /// cache that turns over keeps this near zero.
    pub old_count: usize,
    pub old_bytes: u64,
}

/// The age past which [`Line`] counts an allocation as old.
pub const OLD: std::time::Duration = std::time::Duration::from_secs(600);

/// `device`'s holdings by kind, largest first.
pub fn snapshot(device: vk::Device) -> Vec<Line> {
    let now = Instant::now();
    let mut lines: Vec<Line> = with(|b| {
        let mut by: HashMap<&'static str, Line> = HashMap::new();
        for e in b.values().filter(|e| e.device == device.as_raw()) {
            let l = by.entry(e.kind).or_insert_with(|| Line {
                kind: e.kind,
                ..Line::default()
            });
            l.count += 1;
            l.bytes += e.size;
            if now.duration_since(e.born) >= OLD {
                l.old_count += 1;
                l.old_bytes += e.size;
            }
        }
        by.into_values().collect()
    });
    lines.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.kind.cmp(b.kind)));
    lines
}

/// Bytes `device` holds in all.
pub fn total(device: vk::Device) -> u64 {
    with(|b| {
        b.values()
            .filter(|e| e.device == device.as_raw())
            .map(|e| e.size)
            .sum()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book_follows_record_relabel_forget() {
        let dev = vk::Device::from_raw(0xd1);
        let (a, b) = (vk::DeviceMemory::from_raw(1), vk::DeviceMemory::from_raw(2));
        record(dev, a, 100, "texture");
        record(dev, b, 50, "texture");
        record(vk::Device::from_raw(0xd2), a, 7, "texture"); // another device's
        relabel(dev, b, "target");
        let s = snapshot(dev);
        assert_eq!(
            s.iter()
                .map(|l| (l.kind, l.count, l.bytes))
                .collect::<Vec<_>>(),
            [("texture", 1, 100), ("target", 1, 50)]
        );
        assert_eq!(total(dev), 150);
        forget(dev, a);
        forget(dev, b);
        assert_eq!(total(dev), 0);
        assert_eq!(total(vk::Device::from_raw(0xd2)), 7);
    }
}
