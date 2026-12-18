//! Local on-device OCR via Apple Vision (`VNRecognizeTextRequest`) for
//! verifying typed text and reading visible tables without cloud calls.

use gemdive_core::Rect;

use crate::{crop_jpeg, CaptureError, CapturedFrame};

/// Extracts recognized text lines from `frame` (or a cropped `region` in pixel
/// coordinates).
pub fn recognize_text(
    frame: &CapturedFrame,
    region: Option<Rect>,
) -> Result<Vec<String>, CaptureError> {
    let jpeg = match region {
        Some(r) => crop_jpeg(frame, r, 4, 90)?,
        None => frame.encode_jpeg(2_048, 90)?,
    };
    #[cfg(target_os = "macos")]
    {
        macos::recognize_jpeg(&jpeg)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = jpeg;
        Err(CaptureError::Unavailable)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::ptr;

    use core_foundation::base::TCFType;
    use core_foundation::data::CFData;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::CFString;
    use objc2::msg_send;
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyClass, AnyObject};

    use crate::CaptureError;

    #[link(name = "Vision", kind = "framework")]
    extern "C" {}

    pub fn recognize_jpeg(jpeg: &[u8]) -> Result<Vec<String>, CaptureError> {
        autoreleasepool(|_| unsafe {
            let handler_cls =
                AnyClass::get(c"VNImageRequestHandler").ok_or(CaptureError::Unavailable)?;
            let req_cls =
                AnyClass::get(c"VNRecognizeTextRequest").ok_or(CaptureError::Unavailable)?;
            let arr_cls = AnyClass::get(c"NSArray").ok_or(CaptureError::Unavailable)?;

            let data = CFData::from_buffer(jpeg);
            let empty_opts: CFDictionary<CFString, CFString> = CFDictionary::from_CFType_pairs(&[]);

            let handler_alloc: *mut AnyObject = msg_send![handler_cls, alloc];
            let handler: *mut AnyObject = msg_send![
                handler_alloc,
                initWithData: data.as_CFTypeRef() as *const AnyObject,
                options: empty_opts.as_CFTypeRef() as *const AnyObject
            ];
            if handler.is_null() {
                return Err(CaptureError::Unavailable);
            }

            let request: *mut AnyObject = msg_send![req_cls, new];
            if request.is_null() {
                let _: () = msg_send![handler, release];
                return Err(CaptureError::Unavailable);
            }

            let requests: *mut AnyObject = msg_send![arr_cls, arrayWithObject: request];
            let mut err: *mut c_void = ptr::null_mut();
            let ok: bool =
                msg_send![handler, performRequests: requests, error: &mut err as *mut *mut c_void];

            let mut lines = Vec::new();
            if ok {
                let results: *mut AnyObject = msg_send![request, results];
                if !results.is_null() {
                    let count: usize = msg_send![results, count];
                    for i in 0..count {
                        let obs: *mut AnyObject = msg_send![results, objectAtIndex: i];
                        if obs.is_null() {
                            continue;
                        }
                        let candidates: *mut AnyObject = msg_send![obs, topCandidates: 1usize];
                        if candidates.is_null() {
                            continue;
                        }
                        let first: *mut AnyObject = msg_send![candidates, firstObject];
                        if first.is_null() {
                            continue;
                        }
                        let ns_str: *mut AnyObject = msg_send![first, string];
                        if !ns_str.is_null() {
                            let utf8: *const i8 = msg_send![ns_str, UTF8String];
                            if !utf8.is_null() {
                                if let Ok(s) = std::ffi::CStr::from_ptr(utf8).to_str() {
                                    lines.push(s.to_string());
                                }
                            }
                        }
                    }
                }
            }

            let _: () = msg_send![request, release];
            let _: () = msg_send![handler, release];
            Ok(lines)
        })
    }
}
