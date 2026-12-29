use std::io;
use std::marker::PhantomData;
use std::ptr::{from_ref, null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE};
use windows_sys::Win32::Security::SECURITY_CAPABILITIES;
use windows_sys::Win32::System::Threading::{
    DeleteProcThreadAttributeList, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
    UpdateProcThreadAttribute,
};
use windows_sys::Win32::System::WindowsProgramming::PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;

use crate::{ProcessPolicy, check};

static CHILD_POLICY: u32 = PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;

pub(super) struct Attributes<'a> {
    storage: Box<[usize]>,
    values: PhantomData<&'a ()>,
}

impl<'a> Attributes<'a> {
    pub(super) fn new(
        security: &'a SECURITY_CAPABILITIES,
        job: &'a HANDLE,
        mitigations: &'a u64,
        processes: ProcessPolicy,
    ) -> io::Result<Self> {
        let entries = [
            (
                PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
                from_ref(mitigations).cast(),
                size_of_val(mitigations),
            ),
            (
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                from_ref(security).cast(),
                size_of_val(security),
            ),
            (
                PROC_THREAD_ATTRIBUTE_JOB_LIST,
                from_ref(job).cast(),
                size_of_val(job),
            ),
            (
                PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
                from_ref(&CHILD_POLICY).cast(),
                size_of_val(&CHILD_POLICY),
            ),
        ];
        let entries = entries.into_iter().filter(|(key, _, _)| {
            *key != PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY || processes == ProcessPolicy::Single
        });
        let count = crate::win32_size(entries.clone().count())?;
        let mut bytes = 0;
        // SAFETY: The null list requests the required buffer size.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &raw mut bytes) };
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER.cast_signed()) || bytes == 0 {
            return Err(error);
        }

        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())].into_boxed_slice();
        // SAFETY: The allocation is pointer-aligned and holds at least the requested bytes.
        check(unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), count, 0, &raw mut bytes)
        })?;
        let mut list = Self {
            storage,
            values: PhantomData,
        };
        for (key, value, size) in entries {
            // SAFETY: Each typed value matches its attribute and outlives the list.
            check(unsafe {
                UpdateProcThreadAttribute(
                    list.as_ptr(),
                    0,
                    key as usize,
                    value,
                    size,
                    null_mut(),
                    null(),
                )
            })?;
        }
        Ok(list)
    }

    pub(super) fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.storage.as_mut_ptr().cast()
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: Only initialized lists reach Drop and the backing storage is still live.
        unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
    }
}
