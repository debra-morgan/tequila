use std::ptr::{null, null_mut};

use super::*;
use crate::xtask::tests::MANUAL;

#[test]
fn the_task_queue_object_reaches_the_functions() {
    let (mut object, mut other) = (null(), std::ptr::dangling());
    // SAFETY: ids and locals to write to; the slots have these signatures.
    unsafe {
        assert_eq!(xrt_pc_QueryApiImpl(&TASK_QUEUE, &TASK_QUEUE, &mut object), S_OK);
        assert_eq!(xrt_pc_query_api(&TASK_QUEUE, null(), &mut other), E_INVALIDARG);
        let unknown = Guid { data1: 1, ..TASK_QUEUE };
        assert_eq!(xrt_pc_query_api(&unknown, &unknown, &mut other), NOT_SUPPORTED);
        assert_eq!(xrt_pc_query_api(&TASK_QUEUE, &TASK_QUEUE, null_mut()), E_INVALIDARG);
        assert!(other.is_null());

        let slot = |offset: usize| (*object).vtable.add(offset / 8).read();
        type Create = unsafe extern "win64" fn(This, u32, u32, *mut QueueHandle) -> HRESULT;
        type Dispatch = unsafe extern "win64" fn(This, QueueHandle, u32, u32) -> bool;
        type Close = unsafe extern "win64" fn(This, QueueHandle);
        type Plain = unsafe extern "win64" fn(This) -> HRESULT;
        let mut queue = null();
        assert_eq!(std::mem::transmute::<*const (), Create>(slot(0x60))(object, MANUAL, MANUAL, &mut queue), S_OK);
        assert!(!std::mem::transmute::<*const (), Dispatch>(slot(0x80))(object, queue, 0, 0));
        std::mem::transmute::<*const (), Close>(slot(0x88))(object, queue);
        assert!(crate::xtask::queue(queue).is_none());
        assert_eq!(std::mem::transmute::<*const (), Plain>(slot(0x10))(object), 1);
        assert_eq!(std::mem::transmute::<*const (), Plain>(slot(0x40))(object), E_NOTIMPL);
    }
}

#[test]
fn title_ids_parse() {
    let config = |id: &str| format!("<?xml?><!-- <TitleId>1</TitleId> -->\n<Game a=\"1\">\n<TitleId>{id}</TitleId></Game>");
    assert_eq!(title_id(&config("7C0dE123")), Ok(0x7C0D_E123));
    assert_eq!(title_id(&config(" 0x7C 0D\r\n")), Ok(0x7C0D));
    for id in ["", "123456789", "xyz"] {
        assert!(title_id(&config(id)).is_err(), "{id}");
    }
    assert!(title_id("<TitleId>1</TitleId>").is_err());
}

#[test]
fn the_system_answers_as_a_pc() {
    let (mut buffer, mut used) = ([0xffu8; 0x2d], 0);
    // SAFETY: the buffer has the size it is given.
    unsafe {
        assert_eq!(XSystemGetConsoleId(0x27, buffer.as_mut_ptr(), &mut used), S_OK);
        assert_eq!((used, buffer[0x26], buffer[0x27]), (0x27, 0, 0xff));
        assert_eq!(XSystemGetAppSpecificDeviceId(0x2d, buffer.as_mut_ptr(), &mut used), S_OK);
        assert_eq!(used, 0x2d);
        assert_eq!(XSystemGetXboxLiveSandboxId(6, buffer.as_mut_ptr(), null_mut()), E_NOT_SUFFICIENT_BUFFER);
    }
    let info = XSystemGetAnalyticsInfo();
    assert!(info.os[0] >= 10 && info.os == info.hosting_os && info.form.starts_with(b"Desktop\0"));
    assert_eq!((0..40).filter(|&f| XGameRuntimeIsFeatureAvailable(f)).count(), 9);
}

#[test]
fn time_sensitivity_is_the_threads_own() {
    XThreadSetTimeSensitive(1);
    XThreadAssertNotTimeSensitive();
    assert!(XThreadIsTimeSensitive());
    assert!(!std::thread::spawn(|| XThreadIsTimeSensitive()).join().unwrap());
    XThreadSetTimeSensitive(0);
}
