//! Boot-owned legacy PCI virtqueue. The queue and bounce buffer are private
//! for this boot. Only bounded copies cross the CEXT endpoint.
use super::host;
use core::sync::atomic::{Ordering, fence};
use spin::Mutex;
use x86_64::instructions::port::Port;

const PAGE: usize = 4096;
const MAX_DEVICES: usize = 17;
const UNKNOWN: i32 = mochi_cext_abi::v1::OUTCOME_UNKNOWN;
static DISKS: Mutex<Option<Disks>> = Mutex::new(None);

struct Disks {
    queues: [Option<Queue>; MAX_DEVICES],
    selected: Option<usize>,
}

#[derive(Clone, Copy, Default)]
struct Geometry {
    config: [u32; 6],
    features: u32,
}

struct Queue {
    base: u16,
    size: usize,
    physical: u64,
    mapped: usize,
    used: usize,
    head: u16,
    stopped: bool,
    geometry: Geometry,
}

fn align(size: usize) -> usize {
    size.next_multiple_of(PAGE)
}

impl Disks {
    fn discover() -> Result<Self, i32> {
        let mut queues = [const { None }; MAX_DEVICES];
        let mut count = 0;
        // Never truncate the candidate set. A skipped disk could contain a
        // duplicate ESP identity. No data writes before explicit selection.
        for bus in 0..=255u32 {
            let mut multifunction = false;
            for devfn in 0..256u32 {
                let first = devfn & 7 == 0;
                if !first && !multifunction {
                    continue;
                }
                let address = 0x8000_0000 | bus << 16 | devfn << 8;
                let config = |offset| unsafe {
                    Port::<u32>::new(0xcf8).write(address | offset);
                    Port::<u32>::new(0xcfc).read()
                };
                let identity = config(0);
                if first {
                    multifunction = identity as u16 != 0xffff && config(12) & (1 << 23) != 0;
                }
                if identity != 0x1001_1af4 {
                    continue;
                }
                let bar = config(16);
                if bar & 1 == 0 || !(0x100..=0xffc0).contains(&(bar & !3)) {
                    return Err(-6);
                }
                let base = (bar & !3) as u16;
                let command = config(4) as u16;
                if count == MAX_DEVICES {
                    return Err(-22);
                }
                // SAFETY: this legacy PCI function belongs to the boot adapter.
                unsafe {
                    Port::<u16>::new(0xcfc).write(command | 5);
                    Port::<u8>::new(base + 18).write(0);
                    Port::<u8>::new(base + 18).write(3);
                }
                let reg = |offset: u16| unsafe { Port::<u32>::new(base + offset).read() };
                let features = reg(0);
                let config = core::array::from_fn(|i| reg(20 + 4 * i as u16));
                queues[count] = Some(Queue::open(base, Geometry { config, features })?);
                count += 1;
            }
        }
        if count == 0 {
            return Err(-6);
        }
        Ok(Self {
            queues,
            selected: None,
        })
    }

    fn disk(&mut self, index: u64) -> Result<&mut Queue, i32> {
        self.queues
            .get_mut(usize::try_from(index).map_err(|_| -22)?)
            .and_then(Option::as_mut)
            .ok_or(-6)
    }
}

impl Queue {
    fn open(base: u16, geometry: Geometry) -> Result<Self, i32> {
        let features = geometry.features;
        // SAFETY: the selected legacy BAR is active and owned by this adapter.
        let size = unsafe {
            Port::<u32>::new(base + 4).write(features & (1 << 9));
            Port::<u16>::new(base + 14).write(0);
            usize::from(Port::<u16>::new(base + 12).read())
        };
        if !(4..=1024).contains(&size) || !size.is_power_of_two() {
            return Err(-22);
        }
        let used = align(size * 18 + 6);
        let length = used + align(6 + 8 * size) + 2 * PAGE;
        let host = host()?;
        let memory = (host.api.pin)(host.id, (length / PAGE) as u32);
        let physical = memory.device;
        let mapped = memory.mapped as usize;
        if mapped == 0 || physical == 0 {
            return Err(-12);
        }
        let pfn = u32::try_from(physical >> 12).map_err(|_| -12)?;
        // SAFETY: allocate_contiguous_frames reserved this complete direct-map
        // range. It remains pinned even after a timeout or malformed completion.
        unsafe {
            (mapped as *mut u8).write_bytes(0, length);
            Port::<u32>::new(base + 8).write(pfn);
            Port::<u8>::new(base + 18).write(7);
        }
        Ok(Self {
            base,
            size,
            physical,
            mapped,
            used,
            head: 0,
            stopped: false,
            geometry,
        })
    }

    fn transfer(
        &mut self,
        kind: u32,
        argument: u64,
        direction: u8,
        bytes: &mut [u8],
    ) -> Result<(), i32> {
        if self.stopped {
            return Err(UNKNOWN);
        }
        let clock = host()?.api.milliseconds;
        let input = direction == INPUT;
        let empty = direction == COMMAND;
        if bytes.len() > PAGE || empty != bytes.is_empty() {
            return Err(-22);
        }
        let header = self.used + align(6 + 8 * self.size);
        let data = header + PAGE;
        let status = header + 16;
        let avail = self.size * 16;
        let slot = usize::from(self.head) % self.size;
        let p = self.mapped as *mut u8;
        // SAFETY: all descriptor indices and lengths are locally constructed
        // within the pinned range. The device sees exactly one chain at a time.
        unsafe {
            let descriptor = |index: usize, offset: usize, length: u32, flags: u16, next: u16| {
                let entry = p.add(index * 16);
                entry
                    .cast::<u64>()
                    .write_volatile(self.physical + offset as u64);
                entry.add(8).cast::<u32>().write_volatile(length);
                entry.add(12).cast::<u16>().write_volatile(flags);
                entry.add(14).cast::<u16>().write_volatile(next);
            };
            p.add(header).cast::<u64>().write_volatile(u64::from(kind));
            p.add(header + 8).cast::<u64>().write_volatile(argument);
            p.add(status).write_volatile(0xff);
            if direction == OUTPUT {
                p.add(data)
                    .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            }
            descriptor(0, header, 16, 1, if empty { 2 } else { 1 });
            descriptor(1, data, bytes.len() as u32, if input { 3 } else { 1 }, 2);
            descriptor(2, status, 1, 2, 0);
            p.add(avail).cast::<u16>().write_volatile(1);
            p.add(avail + 4 + slot * 2).cast::<u16>().write_volatile(0);
            fence(Ordering::Release);
            self.head = self.head.wrapping_add(1);
            p.add(avail + 2).cast::<u16>().write_volatile(self.head);
            fence(Ordering::SeqCst);
            Port::<u16>::new(self.base + 16).write(0);
            let start = clock();
            while clock().wrapping_sub(start) < 30_000 {
                if p.add(self.used + 2).cast::<u16>().read_volatile() != self.head {
                    core::hint::spin_loop();
                    continue;
                }
                fence(Ordering::Acquire);
                let entry = p.add(self.used + 4 + slot * 8);
                if entry.cast::<u32>().read_volatile() != 0
                    || entry.add(4).cast::<u32>().read_volatile()
                        != if input { bytes.len() as u32 + 1 } else { 1 }
                {
                    break;
                }
                match p.add(status).read_volatile() {
                    0 => {}
                    1 | 2 => return Err(-5),
                    // An unchanged or invalid device status cannot establish
                    // whether a mutating request reached the medium.
                    _ => break,
                }
                if input {
                    bytes
                        .as_mut_ptr()
                        .copy_from_nonoverlapping(p.add(data), bytes.len());
                }
                return Ok(());
            }
        }
        self.stopped = true;
        Err(UNKNOWN)
    }
}

const INPUT: u8 = 4;
const OUTPUT: u8 = 5;
const COMMAND: u8 = 6;

pub(super) fn exchange(op: u64, frame: &mut [u8]) -> Result<(), i32> {
    let (word, bytes) = frame.split_at_mut_checked(8).ok_or(-22)?;
    let argument = u64::from_le_bytes(word[..].try_into().map_err(|_| -22)?);
    let mut guard = DISKS.lock();
    if guard.is_none() {
        *guard = Some(Disks::discover()?);
    }
    let disks = guard.as_mut().ok_or(-6)?;
    let value = match op {
        1 if argument == 0 && bytes.is_empty() => 1u64 << 48,
        2 if bytes.len() == 24 && argument <= MAX_DEVICES as u64 => {
            let Ok(queue) = disks.disk(argument) else {
                word.fill(0);
                return Ok(());
            };
            for (slot, value) in bytes.chunks_exact_mut(4).zip(queue.geometry.config) {
                slot.copy_from_slice(&value.to_le_bytes());
            }
            (1 << 32) | u64::from(queue.geometry.features)
        }
        3 if disks.selected.is_none() && bytes.is_empty() => {
            disks.disk(argument)?;
            disks.selected = Some(argument as usize);
            0
        }
        _ if matches!(op as u8, INPUT | OUTPUT | COMMAND) && op >> 48 == 0 => {
            let index = (op >> 8) & 255;
            let direction = op as u8;
            let command = (op >> 16) as u32;
            // Before selection only the read-only probe is available.
            if let Some(selected) = disks.selected {
                if index != selected as u64 {
                    return Err(-30);
                }
            } else if direction != INPUT || command != 0 {
                return Err(-30);
            }
            disks
                .disk(index)?
                .transfer(command, argument, direction, bytes)?;
            0
        }
        _ => return Err(-22),
    };
    word.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

pub(super) fn active() -> bool {
    DISKS.lock().is_some()
}
