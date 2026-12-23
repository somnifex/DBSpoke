// DBSpoke 修改：在分发按键前释放每个已取得的 X11 事件数据。
use std::{
  os::raw::{c_int, c_uchar},
  ptr,
};

use x11_dl::{xinput2, xlib};

use crate::event::{DeviceEvent, ElementState, RawKeyEvent};

use super::keycode_from_scancode;

/// Spawn Device event thread. Only works on x11 since wayland doesn't have such global events.
pub fn spawn(device_tx: async_channel::Sender<DeviceEvent>) {
  std::thread::spawn(move || unsafe {
    let xlib = xlib::Xlib::open().unwrap();
    let xinput2 = xinput2::XInput2::open().unwrap();
    let display = (xlib.XOpenDisplay)(ptr::null());
    let root = (xlib.XDefaultRootWindow)(display);
    // TODO Add more device event mask
    let mask = xinput2::XI_RawKeyPressMask | xinput2::XI_RawKeyReleaseMask;
    let mut event_mask = xinput2::XIEventMask {
      deviceid: xinput2::XIAllMasterDevices,
      mask: &mask as *const _ as *mut c_uchar,
      mask_len: std::mem::size_of_val(&mask) as c_int,
    };
    (xinput2.XISelectEvents)(display, root, &mut event_mask as *mut _, 1);

    loop {
      let mut event = std::mem::MaybeUninit::uninit();
      (xlib.XNextEvent)(display, event.as_mut_ptr());
      let mut event = event.assume_init();

      // XFilterEvent tells us when an event has been discarded by the input method.
      // Specifically, this involves all of the KeyPress events in compose/pre-edit sequences,
      // along with an extra copy of the KeyRelease events. This also prevents backspace and
      // arrow keys from being detected twice.
      if xlib::True == {
        (xlib.XFilterEvent)(&mut event, {
          let xev: &xlib::XAnyEvent = event.as_ref();
          xev.window
        })
      } {
        continue;
      }

      let event_type = event.get_type();
      if event_type == xlib::GenericEvent {
        let mut xev = event.generic_event_cookie;
        if (xlib.XGetEventData)(display, &mut xev) == xlib::True {
          // XGetEventData 成功后由调用方释放。先复制按键值，避免提前退出时遗漏。
          let key = match xev.evtype {
            xinput2::XI_RawKeyPress | xinput2::XI_RawKeyRelease => {
              let raw = &*xev.data.cast::<xinput2::XIRawEvent>();
              Some((raw.detail as u32, raw.evtype))
            }
            _ => None,
          };
          (xlib.XFreeEventData)(display, &mut xev);

          if let Some((scancode, kind)) = key {
            let event = RawKeyEvent {
              physical_key: keycode_from_scancode(scancode),
              state: if kind == xinput2::XI_RawKeyPress {
                ElementState::Pressed
              } else {
                ElementState::Released
              },
            };
            if let Err(e) = device_tx.send_blocking(DeviceEvent::Key(event)) {
              log::info!("Failed to send device event {} since receiver is closed. Closing x11 thread along with it", e);
              break;
            }
          }
        }
      }
    }
  });
}
