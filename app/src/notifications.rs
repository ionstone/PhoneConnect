//! Native macOS notifications with OTP "Copy to clipboard" action support.

use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(not(target_os = "macos"))]
use tauri::AppHandle;
#[cfg(not(target_os = "macos"))]
use tauri_plugin_notification::NotificationExt;

use crate::main_thread;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_notification_id() -> String {
    format!("phoneconnect-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed))
}

#[cfg(target_os = "macos")]
pub use macos::Notifications;

pub fn copy_to_clipboard(text: &str) {
    #[cfg(target_os = "macos")]
    macos::copy_text_to_pasteboard(text);
    #[cfg(not(target_os = "macos"))]
    let _ = text;
}

#[cfg(not(target_os = "macos"))]
pub struct Notifications {
    app: AppHandle,
}

#[cfg(not(target_os = "macos"))]
impl Notifications {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }

    pub fn notify_plain(&self, title: &str, body: &str) {
        let _ = self.app.notification().builder().title(title).body(body).show();
    }

    pub fn notify_message(
        &self,
        sender: &str,
        body: &str,
        _thread: i64,
        otp: Option<&str>,
        _photo: Option<&str>,
    ) {
        let title = match otp {
            Some(code) => format!("{sender} · OTP {code}"),
            None => sender.to_owned(),
        };
        let _ = self.app.notification().builder().title(title).body(body).show();
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ptr;

    use block2::{Block, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject, NSObjectProtocol};
    use objc2::{define_class, msg_send, AnyThread};
    use objc2_foundation::{NSArray, NSDictionary, NSSet, NSString};
    use tauri::AppHandle;
    use tauri_plugin_notification::NotificationExt;

    use super::{main_thread, next_notification_id};

    const AUTH_BADGE_SOUND_ALERT: usize = (1 << 0) | (1 << 1) | (1 << 2);
    const PRESENT_SOUND_LIST_BANNER: usize = (1 << 1) | (1 << 3) | (1 << 4);
    const PRESENT_LIST_ONLY: usize = 1 << 3;
    const INTERRUPTION_LEVEL_PASSIVE: usize = 0;
    const ACTION_OPTION_NONE: usize = 0;
    const CATEGORY_OPTION_NONE: usize = 0;

    const CATEGORY_MESSAGE_OTP: &str = "PHONECONNECT_MESSAGE_OTP";
    const CATEGORY_MESSAGE_PLAIN: &str = "PHONECONNECT_MESSAGE_PLAIN";
    const ACTION_COPY_OTP: &str = "COPY_OTP";
    const KEY_OTP: &str = "otp";
    const KEY_THREAD: &str = "thread";

    #[link(name = "UserNotifications", kind = "framework")]
    extern "C" {
        static UNNotificationDefaultActionIdentifier: Option<&'static NSString>;
    }

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {
        static NSPasteboardTypeString: Option<&'static NSString>;
    }

    pub struct NotificationIvars;

    define_class!(
        // SAFETY: `NSObject` has no subclassing requirements and `NotificationIvars` is a ZST.
        #[unsafe(super(NSObject))]
        #[name = "PhoneConnectNotificationDelegate"]
        #[ivars = NotificationIvars]
        pub struct NotificationDelegate;

        unsafe impl NSObjectProtocol for NotificationDelegate {}

        impl NotificationDelegate {
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: *mut AnyObject,
                notification: *mut AnyObject,
                completion_handler: *mut Block<dyn Fn(usize)>,
            ) {
                let options = if is_message_notification(notification) {
                    PRESENT_LIST_ONLY
                } else {
                    PRESENT_SOUND_LIST_BANNER
                };
                if !completion_handler.is_null() {
                    // SAFETY: Apple passes a valid ObjC completion block expecting presentation flags.
                    unsafe { (*completion_handler).call((options,)) };
                }
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive_response(
                &self,
                _center: *mut AnyObject,
                response: *mut AnyObject,
                completion_handler: *mut Block<dyn Fn()>,
            ) {
                if !response.is_null() {
                    handle_notification_response(response);
                }
                if !completion_handler.is_null() {
                    // SAFETY: Apple passes a valid void completion block.
                    unsafe { (*completion_handler).call(()) };
                }
            }
        }
    );

    impl NotificationDelegate {
        fn new() -> Retained<Self> {
            let alloc = Self::alloc().set_ivars(NotificationIvars);
            // SAFETY: Standard `-[NSObject init]` on freshly allocated zero-ivar delegate.
            unsafe { msg_send![super(alloc), init] }
        }
    }

    pub struct Notifications {
        app: AppHandle,
        center: Option<Retained<AnyObject>>,
        _delegate: Option<Retained<NotificationDelegate>>,
    }

    impl Notifications {
        pub fn new(app: AppHandle) -> Self {
            let Some(center) = bundled_notification_center() else {
                return Self {
                    app,
                    center: None,
                    _delegate: None,
                };
            };
            let delegate = NotificationDelegate::new();
            // SAFETY: Main-thread configuration of the shared `UNUserNotificationCenter`.
            unsafe {
                let _: () = msg_send![&*center, setDelegate: &*delegate];
            }
            register_categories(&center);
            request_authorization(&center);
            Self {
                app,
                center: Some(center),
                _delegate: Some(delegate),
            }
        }

        pub fn notify_plain(&self, title: &str, body: &str) {
            if let Some(center) = &self.center {
                post_un_notification(
                    center,
                    NotificationPayload {
                        title,
                        subtitle: None,
                        body,
                        thread: None,
                        otp: None,
                        photo: None,
                        passive: false,
                    },
                );
            } else {
                let _ = self.app.notification().builder().title(title).body(body).show();
            }
        }

        pub fn notify_message(
            &self,
            sender: &str,
            body: &str,
            thread: i64,
            otp: Option<&str>,
            photo: Option<&str>,
        ) {
            if let Some(center) = &self.center {
                // `message-hud` presents the live floating macOS banner; Notification Center
                // archives a passive entry silently without popping a duplicate OS banner.
                play_message_sound();
                let subtitle = otp.map(|code| format!("OTP: {code}"));
                post_un_notification(
                    center,
                    NotificationPayload {
                        title: sender,
                        subtitle: subtitle.as_deref(),
                        body,
                        thread: Some(thread),
                        otp,
                        photo,
                        passive: true,
                    },
                );
            } else {
                let title = match otp {
                    Some(code) => format!("{sender} · OTP {code}"),
                    None => sender.to_owned(),
                };
                let _ = self.app.notification().builder().title(title).body(body).show();
            }
        }
    }

    fn is_message_notification(notification: *mut AnyObject) -> bool {
        if notification.is_null() {
            return false;
        }
        // SAFETY: `UNNotification -> request -> content -> categoryIdentifier`.
        unsafe {
            let req: *mut AnyObject = msg_send![notification, request];
            if req.is_null() {
                return false;
            }
            let content: *mut AnyObject = msg_send![req, content];
            if content.is_null() {
                return false;
            }
            let cat: *mut NSString = msg_send![content, categoryIdentifier];
            if cat.is_null() {
                return false;
            }
            let cat_str = (*cat).to_string();
            cat_str == CATEGORY_MESSAGE_OTP || cat_str == CATEGORY_MESSAGE_PLAIN
        }
    }

    fn play_message_sound() {
        let Some(sound_cls) = AnyClass::get(c"NSSound") else {
            return;
        };
        let name = NSString::from_str("Pop");
        // SAFETY: `NSSound +soundNamed:` returns an autoreleased system sound or nil.
        unsafe {
            let sound: *mut AnyObject = msg_send![sound_cls, soundNamed: &*name];
            if !sound.is_null() {
                let _: Bool = msg_send![sound, play];
            }
        }
    }

    fn bundled_notification_center() -> Option<Retained<AnyObject>> {
        // `UNUserNotificationCenter.currentNotificationCenter` aborts in unbundled CLI processes
        // (such as `cargo test`), so only touch it when running inside a `.app` bundle.
        let bundle_cls = AnyClass::get(c"NSBundle")?;
        // SAFETY: `NSBundle.mainBundle` returns a singleton `NSBundle`.
        let bundle: *mut AnyObject = unsafe { msg_send![bundle_cls, mainBundle] };
        if bundle.is_null() {
            return None;
        }
        // SAFETY: `bundleURL` / `pathExtension` / `bundleIdentifier` return standard Foundation objects.
        unsafe {
            let bundle_id: *mut NSString = msg_send![bundle, bundleIdentifier];
            let url: *mut AnyObject = msg_send![bundle, bundleURL];
            if bundle_id.is_null() || url.is_null() {
                return None;
            }
            let ext: *mut NSString = msg_send![url, pathExtension];
            if ext.is_null() || (*ext).to_string() != "app" {
                return None;
            }
        }
        let center_cls = AnyClass::get(c"UNUserNotificationCenter")?;
        // SAFETY: Validated `.app` bundle context; `currentNotificationCenter` is safe here.
        let center_ptr: *mut AnyObject = unsafe { msg_send![center_cls, currentNotificationCenter] };
        unsafe { Retained::retain(center_ptr) }
    }

    fn register_categories(center: &AnyObject) {
        let Some(action_cls) = AnyClass::get(c"UNNotificationAction") else {
            return;
        };
        let Some(category_cls) = AnyClass::get(c"UNNotificationCategory") else {
            return;
        };
        let copy_id = NSString::from_str(ACTION_COPY_OTP);
        let copy_title = NSString::from_str("Copy to clipboard");
        let otp_cat_id = NSString::from_str(CATEGORY_MESSAGE_OTP);
        let plain_cat_id = NSString::from_str(CATEGORY_MESSAGE_PLAIN);
        let empty_intents: Retained<NSArray<NSString>> = NSArray::new();
        // SAFETY: Class factory calls matching `UNNotificationAction` / `UNNotificationCategory` signatures.
        unsafe {
            let copy_action: *mut AnyObject = msg_send![
                action_cls,
                actionWithIdentifier: &*copy_id,
                title: &*copy_title,
                options: ACTION_OPTION_NONE
            ];
            let Some(copy_action) = Retained::retain(copy_action) else {
                return;
            };
            let otp_actions: Retained<NSArray<AnyObject>> = NSArray::from_slice(&[&*copy_action]);
            let plain_actions: Retained<NSArray<AnyObject>> = NSArray::new();
            let otp_cat: *mut AnyObject = msg_send![
                category_cls,
                categoryWithIdentifier: &*otp_cat_id,
                actions: &*otp_actions,
                intentIdentifiers: &*empty_intents,
                options: CATEGORY_OPTION_NONE
            ];
            let plain_cat: *mut AnyObject = msg_send![
                category_cls,
                categoryWithIdentifier: &*plain_cat_id,
                actions: &*plain_actions,
                intentIdentifiers: &*empty_intents,
                options: CATEGORY_OPTION_NONE
            ];
            if let (Some(otp_cat), Some(plain_cat)) = (Retained::retain(otp_cat), Retained::retain(plain_cat)) {
                let categories: Retained<NSSet<AnyObject>> = NSSet::from_slice(&[&*otp_cat, &*plain_cat]);
                let _: () = msg_send![center, setNotificationCategories: &*categories];
            }
        }
    }

    fn describe_ns_error(error: *mut AnyObject) -> String {
        if error.is_null() {
            return String::new();
        }
        // SAFETY: `error` is a valid `NSError *` from an Apple completion callback.
        unsafe {
            let code: isize = msg_send![error, code];
            let domain: *mut NSString = msg_send![error, domain];
            let desc: *mut NSString = msg_send![error, localizedDescription];
            let domain_str = if domain.is_null() {
                "unknown".to_owned()
            } else {
                (*domain).to_string()
            };
            let desc_str = if desc.is_null() {
                String::new()
            } else {
                (*desc).to_string()
            };
            format!("domain={domain_str}, code={code}, desc={desc_str:?}")
        }
    }

    fn request_authorization(center: &AnyObject) {
        let block = RcBlock::new(|granted: Bool, error: *mut AnyObject| {
            if !granted.as_bool() || !error.is_null() {
                let err_info = describe_ns_error(error);
                log::warn!(
                    "logName=notificationAuthDenied, granted={}, {}",
                    granted.as_bool(),
                    err_info
                );
            } else {
                log::info!("logName=notificationAuth, granted=true");
            }
        });
        // SAFETY: Asynchronous `UNUserNotificationCenter` permission request.
        unsafe {
            let _: () = msg_send![
                center,
                requestAuthorizationWithOptions: AUTH_BADGE_SOUND_ALERT,
                completionHandler: &*block
            ];
        }
    }

    struct NotificationPayload<'a> {
        title: &'a str,
        subtitle: Option<&'a str>,
        body: &'a str,
        thread: Option<i64>,
        otp: Option<&'a str>,
        photo: Option<&'a str>,
        passive: bool,
    }

    fn post_un_notification(center: &AnyObject, payload: NotificationPayload<'_>) {
        let NotificationPayload {
            title,
            subtitle,
            body,
            thread,
            otp,
            photo,
            passive,
        } = payload;
        let Some(content_cls) = AnyClass::get(c"UNMutableNotificationContent") else {
            return;
        };
        let Some(request_cls) = AnyClass::get(c"UNNotificationRequest") else {
            return;
        };
        // SAFETY: Alloc/init `UNMutableNotificationContent` and enqueue `UNNotificationRequest`.
        unsafe {
            let content_ptr: *mut AnyObject = msg_send![content_cls, alloc];
            let content_ptr: *mut AnyObject = msg_send![content_ptr, init];
            let Some(content) = Retained::from_raw(content_ptr) else {
                return;
            };
            let title_ns = NSString::from_str(title);
            let body_ns = NSString::from_str(body);
            let _: () = msg_send![&*content, setTitle: &*title_ns];
            let _: () = msg_send![&*content, setBody: &*body_ns];
            if let Some(sub) = subtitle {
                let sub_ns = NSString::from_str(sub);
                let _: () = msg_send![&*content, setSubtitle: &*sub_ns];
            }
            if passive {
                let _: () = msg_send![&*content, setInterruptionLevel: INTERRUPTION_LEVEL_PASSIVE];
            } else if let Some(sound_cls) = AnyClass::get(c"UNNotificationSound") {
                let sound: *mut AnyObject = msg_send![sound_cls, defaultSound];
                if !sound.is_null() {
                    let _: () = msg_send![&*content, setSound: sound];
                }
            }

            if thread.is_some() || otp.is_some() {
                let category_id = if otp.is_some() {
                    CATEGORY_MESSAGE_OTP
                } else {
                    CATEGORY_MESSAGE_PLAIN
                };
                let cat_ns = NSString::from_str(category_id);
                let _: () = msg_send![&*content, setCategoryIdentifier: &*cat_ns];

                let mut keys: Vec<Retained<NSString>> = Vec::new();
                let mut vals: Vec<Retained<NSString>> = Vec::new();
                if let Some(code) = otp {
                    keys.push(NSString::from_str(KEY_OTP));
                    vals.push(NSString::from_str(code));
                }
                if let Some(tid) = thread {
                    keys.push(NSString::from_str(KEY_THREAD));
                    vals.push(NSString::from_str(&tid.to_string()));
                }
                let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
                let val_refs: Vec<&NSString> = vals.iter().map(|v| &**v).collect();
                let user_info = NSDictionary::<NSString, NSString>::from_slices(&key_refs, &val_refs);
                let _: () = msg_send![&*content, setUserInfo: &*user_info];
            }

            let req_id_str = next_notification_id();
            if let Some(attachment) = photo.and_then(|b64| photo_attachment(&req_id_str, b64)) {
                let attachments: Retained<NSArray<AnyObject>> = NSArray::from_slice(&[&*attachment]);
                let _: () = msg_send![&*content, setAttachments: &*attachments];
            }

            let req_id = NSString::from_str(&req_id_str);
            let nil_trigger: *const AnyObject = ptr::null();
            let req_ptr: *mut AnyObject = msg_send![
                request_cls,
                requestWithIdentifier: &*req_id,
                content: &*content,
                trigger: nil_trigger
            ];
            let Some(req) = Retained::retain(req_ptr) else {
                return;
            };
            let completion = RcBlock::new(|error: *mut AnyObject| {
                if !error.is_null() {
                    let err_info = describe_ns_error(error);
                    log::warn!("logName=notificationShowFailed, {err_info}");
                }
            });
            let _: () = msg_send![
                center,
                addNotificationRequest: &*req,
                withCompletionHandler: &*completion
            ];
        }
    }

    fn handle_notification_response(response: *mut AnyObject) {
        // SAFETY: `response` is a non-null `UNNotificationResponse *`.
        unsafe {
            let action_id_ptr: *mut NSString = msg_send![response, actionIdentifier];
            if action_id_ptr.is_null() {
                return;
            }
            let action_id = (*action_id_ptr).to_string();
            let notification: *mut AnyObject = msg_send![response, notification];
            let request: *mut AnyObject = if notification.is_null() {
                ptr::null_mut()
            } else {
                msg_send![notification, request]
            };
            let content: *mut AnyObject = if request.is_null() {
                ptr::null_mut()
            } else {
                msg_send![request, content]
            };
            let user_info: *mut NSDictionary<NSString, AnyObject> = if content.is_null() {
                ptr::null_mut()
            } else {
                msg_send![content, userInfo]
            };

            let otp = read_user_info_str(user_info, KEY_OTP);
            let thread = read_user_info_str(user_info, KEY_THREAD)
                .and_then(|value| value.parse::<i64>().ok());

            if action_id == ACTION_COPY_OTP {
                if let Some(code) = otp {
                    main_thread::post(move |service| {
                        copy_text_to_pasteboard(&code);
                        service.on_otp_copied();
                    });
                }
                return;
            }

            let is_default = UNNotificationDefaultActionIdentifier
                .is_some_and(|default_id| default_id.to_string() == action_id);
            if is_default {
                main_thread::post(move |service| {
                    service.open_notification_target(thread);
                });
            }
        }
    }

    unsafe fn read_user_info_str(
        user_info: *mut NSDictionary<NSString, AnyObject>,
        key: &str,
    ) -> Option<String> {
        if user_info.is_null() {
            return None;
        }
        let key_ns = NSString::from_str(key);
        let value_ptr: *mut NSString = unsafe { msg_send![user_info, objectForKey: &*key_ns] };
        if value_ptr.is_null() {
            None
        } else {
            Some(unsafe { (*value_ptr).to_string() })
        }
    }

    fn decode_base64_jpeg(photo_b64: &str) -> Option<Vec<u8>> {
        let data_cls = AnyClass::get(c"NSData")?;
        let b64_ns = NSString::from_str(photo_b64);
        // SAFETY: Foundation base64 decoding (`NSDataBase64DecodingIgnoreUnknownCharacters = 1`).
        unsafe {
            let alloc: *mut AnyObject = msg_send![data_cls, alloc];
            let data_ptr: *mut AnyObject = msg_send![
                alloc,
                initWithBase64EncodedString: &*b64_ns,
                options: 1usize
            ];
            let data = Retained::from_raw(data_ptr)?;
            let len: usize = msg_send![&*data, length];
            let ptr: *const u8 = msg_send![&*data, bytes];
            if len == 0 || ptr.is_null() {
                return None;
            }
            Some(std::slice::from_raw_parts(ptr, len).to_vec())
        }
    }

    fn prune_old_avatars(dir: &std::path::Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.modified().is_ok_and(|modified| modified < cutoff) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn photo_attachment(req_id: &str, photo_b64: &str) -> Option<Retained<AnyObject>> {
        let bytes = decode_base64_jpeg(photo_b64)?;
        let dir = std::env::temp_dir().join("phoneconnect-notif-avatars");
        std::fs::create_dir_all(&dir).ok()?;
        prune_old_avatars(&dir);
        let path = dir.join(format!("{req_id}.jpg"));
        std::fs::write(&path, bytes).ok()?;
        let path_str = path.to_str()?;
        let url_cls = AnyClass::get(c"NSURL")?;
        let att_cls = AnyClass::get(c"UNNotificationAttachment")?;
        let path_ns = NSString::from_str(path_str);
        let att_id = NSString::from_str("contact-photo");
        // SAFETY: Standard Foundation/UserNotifications file attachment creation.
        unsafe {
            let url: *mut AnyObject = msg_send![url_cls, fileURLWithPath: &*path_ns];
            if url.is_null() {
                let _ = std::fs::remove_file(&path);
                return None;
            }
            let mut error: *mut AnyObject = ptr::null_mut();
            let nil_opts: *const AnyObject = ptr::null();
            let att_ptr: *mut AnyObject = msg_send![
                att_cls,
                attachmentWithIdentifier: &*att_id,
                URL: url,
                options: nil_opts,
                error: &mut error
            ];
            if att_ptr.is_null() {
                if !error.is_null() {
                    log::debug!(
                        "logName=notificationAttachmentFailed, {}",
                        describe_ns_error(error)
                    );
                }
                let _ = std::fs::remove_file(&path);
                return None;
            }
            Retained::retain(att_ptr)
        }
    }

    pub fn copy_text_to_pasteboard(text: &str) {
        let Some(pb_cls) = AnyClass::get(c"NSPasteboard") else {
            return;
        };
        let Some(string_type) = (unsafe { NSPasteboardTypeString }) else {
            return;
        };
        // SAFETY: Main-thread copy to `NSPasteboard.generalPasteboard`.
        unsafe {
            let pb: *mut AnyObject = msg_send![pb_cls, generalPasteboard];
            if pb.is_null() {
                return;
            }
            let _: isize = msg_send![pb, clearContents];
            let ns = NSString::from_str(text);
            let _: Bool = msg_send![pb, setString: &*ns, forType: string_type];
        }
    }
}
