use super::{Handle, long_path};
use std::mem::offset_of;
use std::path::Path;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::*;
use windows::Win32::System::WindowsProgramming::{
    DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
};
use windows::core::PCWSTR;

#[derive(Debug, PartialEq, Eq)]
enum Storage {
    Nvme,
    SataSsd,
    Hdd,
    Usb,
    Removable,
    Network,
    RamDisk,
    Unknown,
}

impl Storage {
    fn readers(&self, cpus: usize) -> usize {
        let limit = match self {
            Self::Nvme | Self::RamDisk => 8,
            Self::SataSsd => 4,
            _ => 1,
        };
        cpus.clamp(1, limit)
    }

    fn fixed(bus: STORAGE_BUS_TYPE, seek_penalty: Option<bool>) -> Self {
        if bus == BusTypeUsb {
            return Self::Usb;
        }
        match seek_penalty {
            Some(true) => Self::Hdd,
            Some(false) if bus == BusTypeNvme => Self::Nvme,
            Some(false) if bus == BusTypeSata || bus == BusTypeAta => Self::SataSsd,
            _ => Self::Unknown,
        }
    }
}

pub(super) fn reader_count(path: &Path) -> usize {
    let storage = detect(path).unwrap_or(Storage::Unknown);
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let count = storage.readers(cpus);
    #[cfg(test)]
    println!("storage={storage:?}, reader limit={count}");
    count
}

fn detect(path: &Path) -> Option<Storage> {
    // A folder may be on a volume mounted inside another drive.
    let path = long_path(path);
    let mut mount = vec![0; path.len() + 1];
    unsafe { GetVolumePathNameW(PCWSTR(path.as_ptr()), &mut mount) }.ok()?;
    let mount = PCWSTR(mount.as_ptr());
    match unsafe { GetDriveTypeW(mount) } {
        DRIVE_RAMDISK => return Some(Storage::RamDisk),
        DRIVE_REMOTE => return Some(Storage::Network),
        DRIVE_REMOVABLE => return Some(Storage::Removable),
        DRIVE_FIXED => (),
        _ => return None,
    }

    let mut volume = [0; 50];
    unsafe { GetVolumeNameForVolumeMountPointW(mount, &mut volume) }.ok()?;
    // Open the volume itself (no trailing slash), requesting metadata access only.
    let end = volume.iter().position(|&c| c == 0)?.checked_sub(1)?;
    if volume[end] != super::SLASH {
        return None;
    }
    volume[end] = 0;
    let handle = Handle(
        unsafe {
            CreateFileW(
                PCWSTR(volume.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES::default(),
                None,
            )
        }
        .ok()?,
    );
    let mut buffer = [0; 1024];
    let device = query(handle.0, StorageDeviceProperty, &mut buffer)?;
    if *device.get(offset_of!(STORAGE_DEVICE_DESCRIPTOR, RemovableMedia))? != 0 {
        return Some(Storage::Removable);
    }
    let offset = offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType);
    let bus = STORAGE_BUS_TYPE(i32::from_le_bytes(
        device.get(offset..offset + 4)?.try_into().ok()?,
    ));
    let seek = query(handle.0, StorageDeviceSeekPenaltyProperty, &mut buffer)
        .and_then(|data| {
            data.get(offset_of!(
                DEVICE_SEEK_PENALTY_DESCRIPTOR,
                IncursSeekPenalty
            ))
        })
        .map(|&flag| flag != 0);
    Some(Storage::fixed(bus, seek))
}

fn query(handle: HANDLE, property: STORAGE_PROPERTY_ID, buffer: &mut [u8]) -> Option<&[u8]> {
    let request = STORAGE_PROPERTY_QUERY {
        PropertyId: property,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut bytes = 0;
    unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const request).cast()),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(buffer.as_mut_ptr().cast()),
            buffer.len() as u32,
            Some(&mut bytes),
            None,
        )
    }
    .ok()?;
    // Descriptors may contain variable-length data. Read only the returned prefix.
    let data = buffer.get(..bytes as usize)?;
    let size = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?) as usize;
    Some(&data[..size.min(data.len())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_readers_by_storage_and_cpu_count() {
        for (bus, seek, expected, limit) in [
            (BusTypeNvme, Some(false), Storage::Nvme, 8),
            (BusTypeSata, Some(false), Storage::SataSsd, 4),
            (BusTypeAta, Some(false), Storage::SataSsd, 4),
            (BusTypeSata, Some(true), Storage::Hdd, 1),
            (BusTypeUsb, Some(false), Storage::Usb, 1),
            (BusTypeUnknown, Some(false), Storage::Unknown, 1),
            (BusTypeSata, None, Storage::Unknown, 1),
            (BusTypeNvme, None, Storage::Unknown, 1),
        ] {
            let storage = Storage::fixed(bus, seek);
            assert_eq!(storage, expected);
            assert_eq!(storage.readers(16), limit);
            assert_eq!(storage.readers(2), limit.min(2));
            assert_eq!(storage.readers(1), 1);
        }
        assert_eq!(Storage::Network.readers(16), 1);
        assert_eq!(Storage::Removable.readers(16), 1);
        assert_eq!(Storage::RamDisk.readers(16), 8);
    }
}
