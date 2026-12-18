//! iOS/Apple Keychain [`CredentialStore`] storing secrets with
//! `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` so background refresh wakes can read
//! credentials after first device unlock without relying on Rune's `WhenUnlocked` default.

use normie_core::credentials::{CredentialStore, CredentialStoreError, StoredCredential};
use std::ffi::c_void;
use std::fmt;
use std::sync::Arc;

pub type CFTypeRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFDataRef = *const c_void;
pub type CFDictionaryRef = *const c_void;
pub type CFIndex = isize;
pub type OSStatus = i32;

pub const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
pub const ERR_SEC_USER_CANCELED: OSStatus = -128;
pub const ERR_SEC_AUTH_FAILED: OSStatus = -25293;
pub const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;
pub const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;

/// CoreFoundation and Security.framework constant pointers used to construct Keychain queries.
#[derive(Clone, Copy)]
pub struct KeychainConstants {
    pub k_bool_true: CFTypeRef,
    pub k_class: CFStringRef,
    pub k_class_generic_password: CFStringRef,
    pub k_attr_service: CFStringRef,
    pub k_attr_account: CFStringRef,
    pub k_attr_accessible: CFStringRef,
    pub k_attr_accessible_after_first_unlock_this_device_only: CFStringRef,
    pub k_value_data: CFStringRef,
    pub k_return_data: CFStringRef,
    pub k_return_attributes: CFStringRef,
    pub k_match_limit: CFStringRef,
    pub k_match_limit_one: CFStringRef,
    /// `Some(kSecMatchLimitAll)` on macOS; `None` on iOS where `SecItemDelete` deletes all
    /// matches by default and rejects `kSecMatchLimit`.
    pub k_match_limit_all: Option<CFStringRef>,
}

/// Low-level CoreFoundation + Security.framework seam for unit-testing Keychain attributes and
/// error mapping without hitting the host Keychain.
pub trait KeychainOps: Send + Sync {
    fn constants(&self) -> KeychainConstants;
    fn cf_release(&self, cf: CFTypeRef);
    fn cf_string_create(&self, bytes: &[u8]) -> CFStringRef;
    fn cf_data_create(&self, bytes: &[u8]) -> CFDataRef;
    fn cf_dictionary_create(&self, keys: &[CFTypeRef], values: &[CFTypeRef]) -> CFDictionaryRef;
    fn cf_dictionary_get_value(&self, dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    fn cf_string_to_rust(&self, s: CFStringRef) -> String;
    fn cf_data_length(&self, d: CFDataRef) -> CFIndex;
    fn cf_data_copy_bytes(&self, d: CFDataRef, len: usize) -> Vec<u8>;
    fn sec_item_update(&self, query: CFDictionaryRef, changes: CFDictionaryRef) -> OSStatus;
    fn sec_item_add(&self, attributes: CFDictionaryRef) -> OSStatus;
    fn sec_item_copy_matching(&self, query: CFDictionaryRef) -> (OSStatus, CFTypeRef);
    fn sec_item_delete(&self, query: CFDictionaryRef) -> OSStatus;
}

struct Owned<'a> {
    ops: &'a dyn KeychainOps,
    ptr: CFTypeRef,
}

impl<'a> Owned<'a> {
    fn new(ops: &'a dyn KeychainOps, ptr: CFTypeRef) -> Self {
        Self { ops, ptr }
    }
}

impl Drop for Owned<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            self.ops.cf_release(self.ptr);
        }
    }
}

fn validate_key(name: &str, kind: &str) -> Result<(), CredentialStoreError> {
    if name.is_empty() {
        return Err(CredentialStoreError::Invalid(format!("empty {kind} name")));
    }
    if name.as_bytes().contains(&0) || CFIndex::try_from(name.len()).is_err() {
        return Err(CredentialStoreError::Invalid(format!(
            "{kind} contains NUL or exceeds length limit"
        )));
    }
    Ok(())
}

fn make_string<'a>(ops: &'a dyn KeychainOps, s: &str) -> Result<Owned<'a>, CredentialStoreError> {
    if CFIndex::try_from(s.len()).is_err() {
        return Err(CredentialStoreError::Invalid(
            "string exceeds CFIndex limit".to_string(),
        ));
    }
    let ptr = ops.cf_string_create(s.as_bytes());
    if ptr.is_null() {
        return Err(CredentialStoreError::Failed(
            "CFStringCreateWithBytes returned null".to_string(),
        ));
    }
    Ok(Owned::new(ops, ptr))
}

fn make_data<'a>(
    ops: &'a dyn KeychainOps,
    bytes: &[u8],
) -> Result<Owned<'a>, CredentialStoreError> {
    if CFIndex::try_from(bytes.len()).is_err() {
        return Err(CredentialStoreError::Invalid(
            "secret exceeds CFIndex limit".to_string(),
        ));
    }
    let ptr = ops.cf_data_create(bytes);
    if ptr.is_null() {
        return Err(CredentialStoreError::Failed(
            "CFDataCreate returned null".to_string(),
        ));
    }
    Ok(Owned::new(ops, ptr))
}

fn make_dictionary<'a>(
    ops: &'a dyn KeychainOps,
    pairs: &[(CFTypeRef, CFTypeRef)],
) -> Result<Owned<'a>, CredentialStoreError> {
    if pairs.iter().any(|(k, v)| k.is_null() || v.is_null()) {
        return Err(CredentialStoreError::Failed(
            "CFDictionaryCreate received null key or value".to_string(),
        ));
    }
    const STACK_CAP: usize = 8;
    let ptr = if pairs.len() <= STACK_CAP {
        let mut keys = [std::ptr::null(); STACK_CAP];
        let mut values = [std::ptr::null(); STACK_CAP];
        for (i, &(k, v)) in pairs.iter().enumerate() {
            keys[i] = k;
            values[i] = v;
        }
        ops.cf_dictionary_create(&keys[..pairs.len()], &values[..pairs.len()])
    } else {
        let keys: Vec<CFTypeRef> = pairs.iter().map(|p| p.0).collect();
        let values: Vec<CFTypeRef> = pairs.iter().map(|p| p.1).collect();
        ops.cf_dictionary_create(&keys, &values)
    };
    if ptr.is_null() {
        return Err(CredentialStoreError::Failed(
            "CFDictionaryCreate returned null".to_string(),
        ));
    }
    Ok(Owned::new(ops, ptr))
}

fn map_os_status(call: &str, code: OSStatus) -> Result<(), CredentialStoreError> {
    match code {
        0 => Ok(()),
        ERR_SEC_USER_CANCELED | ERR_SEC_AUTH_FAILED | ERR_SEC_INTERACTION_NOT_ALLOWED => {
            Err(CredentialStoreError::Denied)
        }
        ERR_SEC_DUPLICATE_ITEM => Err(CredentialStoreError::Failed(format!(
            "{call} failed (errSecDuplicateItem): keychain holds duplicate items for service"
        ))),
        code => Err(CredentialStoreError::Failed(format!(
            "{call} failed ({code})"
        ))),
    }
}

/// Apple Keychain [`CredentialStore`] enforcing `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`.
#[derive(Clone)]
pub struct IosKeychainCredentialStore {
    ops: Arc<dyn KeychainOps>,
}

impl fmt::Debug for IosKeychainCredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IosKeychainCredentialStore")
            .finish_non_exhaustive()
    }
}

impl IosKeychainCredentialStore {
    /// Creates an [`IosKeychainCredentialStore`] backed by a custom [`KeychainOps`] implementation.
    pub fn with_ops(ops: Arc<dyn KeychainOps>) -> Self {
        Self { ops }
    }

    /// Creates the live Apple Security.framework Keychain store.
    #[cfg(target_vendor = "apple")]
    pub fn system() -> Self {
        Self::with_ops(Arc::new(native::RealKeychain))
    }
}

impl CredentialStore for IosKeychainCredentialStore {
    fn read(&self, service: &str) -> Result<Option<StoredCredential>, CredentialStoreError> {
        validate_key(service, "service")?;
        let ops = self.ops.as_ref();
        let c = ops.constants();
        let service = make_string(ops, service)?;
        let query = make_dictionary(
            ops,
            &[
                (c.k_class, c.k_class_generic_password),
                (c.k_attr_service, service.ptr),
                (c.k_return_data, c.k_bool_true),
                (c.k_return_attributes, c.k_bool_true),
                (c.k_match_limit, c.k_match_limit_one),
            ],
        )?;
        let (code, raw_result) = ops.sec_item_copy_matching(query.ptr);
        if code == ERR_SEC_ITEM_NOT_FOUND {
            return Ok(None);
        }
        map_os_status("SecItemCopyMatching", code)?;
        let result = Owned::new(ops, raw_result);
        if result.ptr.is_null() {
            return Ok(None);
        }
        let account =
            ops.cf_string_to_rust(ops.cf_dictionary_get_value(result.ptr, c.k_attr_account));
        let data_ref = ops.cf_dictionary_get_value(result.ptr, c.k_value_data);
        let len = if data_ref.is_null() {
            0
        } else {
            usize::try_from(ops.cf_data_length(data_ref)).unwrap_or(0)
        };
        let secret = if len == 0 {
            Vec::new()
        } else {
            ops.cf_data_copy_bytes(data_ref, len)
        };
        Ok(Some(StoredCredential::new(account, secret)))
    }

    fn write(
        &self,
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), CredentialStoreError> {
        validate_key(service, "service")?;
        validate_key(account, "account")?;
        let ops = self.ops.as_ref();
        let c = ops.constants();
        let service = make_string(ops, service)?;
        let account = make_string(ops, account)?;
        let secret = make_data(ops, secret)?;

        let query = make_dictionary(
            ops,
            &[
                (c.k_class, c.k_class_generic_password),
                (c.k_attr_service, service.ptr),
            ],
        )?;
        let changes = make_dictionary(
            ops,
            &[
                (c.k_attr_account, account.ptr),
                (c.k_value_data, secret.ptr),
                (
                    c.k_attr_accessible,
                    c.k_attr_accessible_after_first_unlock_this_device_only,
                ),
            ],
        )?;
        let update_code = ops.sec_item_update(query.ptr, changes.ptr);
        if update_code != ERR_SEC_ITEM_NOT_FOUND {
            return map_os_status("SecItemUpdate", update_code);
        }

        let attributes = make_dictionary(
            ops,
            &[
                (c.k_class, c.k_class_generic_password),
                (c.k_attr_service, service.ptr),
                (c.k_attr_account, account.ptr),
                (c.k_value_data, secret.ptr),
                (
                    c.k_attr_accessible,
                    c.k_attr_accessible_after_first_unlock_this_device_only,
                ),
            ],
        )?;
        map_os_status("SecItemAdd", ops.sec_item_add(attributes.ptr))
    }

    fn delete(&self, service: &str) -> Result<(), CredentialStoreError> {
        validate_key(service, "service")?;
        let ops = self.ops.as_ref();
        let c = ops.constants();
        let service = make_string(ops, service)?;
        let mut pairs = [(std::ptr::null(), std::ptr::null()); 3];
        pairs[0] = (c.k_class, c.k_class_generic_password);
        pairs[1] = (c.k_attr_service, service.ptr);
        let len = if let Some(limit_all) = c.k_match_limit_all {
            pairs[2] = (c.k_match_limit, limit_all);
            3
        } else {
            2
        };
        let query = make_dictionary(ops, &pairs[..len])?;
        let code = ops.sec_item_delete(query.ptr);
        if code == ERR_SEC_ITEM_NOT_FOUND {
            return Ok(());
        }
        map_os_status("SecItemDelete", code)
    }
}

#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
mod native {
    use super::{
        CFDataRef, CFDictionaryRef, CFIndex, CFStringRef, CFTypeRef, KeychainConstants,
        KeychainOps, OSStatus,
    };
    use std::ffi::c_void;

    type CFAllocatorRef = *const c_void;
    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFRelease(cf: CFTypeRef);
        fn CFStringCreateWithBytes(
            a: CFAllocatorRef,
            bytes: *const u8,
            len: CFIndex,
            encoding: u32,
            bom: u8,
        ) -> CFStringRef;
        fn CFStringGetLength(s: CFStringRef) -> CFIndex;
        fn CFStringGetMaximumSizeForEncoding(len: CFIndex, encoding: u32) -> CFIndex;
        fn CFStringGetCString(s: CFStringRef, buf: *mut u8, size: CFIndex, encoding: u32) -> u8;
        fn CFDataCreate(a: CFAllocatorRef, bytes: *const u8, len: CFIndex) -> CFDataRef;
        fn CFDataGetBytePtr(d: CFDataRef) -> *const u8;
        fn CFDataGetLength(d: CFDataRef) -> CFIndex;
        fn CFDictionaryCreate(
            a: CFAllocatorRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            n: CFIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
        fn CFDictionaryGetValue(d: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecClass: CFStringRef;
        static kSecClassGenericPassword: CFStringRef;
        static kSecAttrService: CFStringRef;
        static kSecAttrAccount: CFStringRef;
        static kSecAttrAccessible: CFStringRef;
        static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: CFStringRef;
        static kSecValueData: CFStringRef;
        static kSecReturnData: CFStringRef;
        static kSecReturnAttributes: CFStringRef;
        static kSecMatchLimit: CFStringRef;
        static kSecMatchLimitOne: CFStringRef;
        #[cfg(target_os = "macos")]
        static kSecMatchLimitAll: CFStringRef;
        fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemDelete(query: CFDictionaryRef) -> OSStatus;
        fn SecItemUpdate(query: CFDictionaryRef, attributes: CFDictionaryRef) -> OSStatus;
    }

    pub(super) struct RealKeychain;

    impl KeychainOps for RealKeychain {
        fn constants(&self) -> KeychainConstants {
            // SAFETY: framework-exported CoreFoundation and Security constant pointers.
            unsafe {
                KeychainConstants {
                    k_bool_true: kCFBooleanTrue,
                    k_class: kSecClass,
                    k_class_generic_password: kSecClassGenericPassword,
                    k_attr_service: kSecAttrService,
                    k_attr_account: kSecAttrAccount,
                    k_attr_accessible: kSecAttrAccessible,
                    k_attr_accessible_after_first_unlock_this_device_only:
                        kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
                    k_value_data: kSecValueData,
                    k_return_data: kSecReturnData,
                    k_return_attributes: kSecReturnAttributes,
                    k_match_limit: kSecMatchLimit,
                    k_match_limit_one: kSecMatchLimitOne,
                    #[cfg(target_os = "macos")]
                    k_match_limit_all: Some(kSecMatchLimitAll),
                    #[cfg(not(target_os = "macos"))]
                    k_match_limit_all: None,
                }
            }
        }

        fn cf_release(&self, cf: CFTypeRef) {
            // SAFETY: `Owned` only calls `cf_release` on a non-null +1 CF object it owns.
            unsafe { CFRelease(cf) };
        }

        fn cf_string_create(&self, bytes: &[u8]) -> CFStringRef {
            let ptr = if bytes.is_empty() {
                std::ptr::null()
            } else {
                bytes.as_ptr()
            };
            // SAFETY: `bytes` is valid UTF-8 with length already checked to fit `CFIndex`.
            unsafe {
                CFStringCreateWithBytes(std::ptr::null(), ptr, bytes.len() as CFIndex, UTF8, 0)
            }
        }

        fn cf_data_create(&self, bytes: &[u8]) -> CFDataRef {
            let ptr = if bytes.is_empty() {
                std::ptr::null()
            } else {
                bytes.as_ptr()
            };
            // SAFETY: `CFDataCreate` copies `bytes` whose length fits `CFIndex`.
            unsafe { CFDataCreate(std::ptr::null(), ptr, bytes.len() as CFIndex) }
        }

        fn cf_dictionary_create(
            &self,
            keys: &[CFTypeRef],
            values: &[CFTypeRef],
        ) -> CFDictionaryRef {
            debug_assert_eq!(keys.len(), values.len());
            // SAFETY: `make_dictionary` verified all keys and values are non-null live CF objects;
            // the predefined callbacks retain them.
            unsafe {
                CFDictionaryCreate(
                    std::ptr::null(),
                    keys.as_ptr(),
                    values.as_ptr(),
                    keys.len() as CFIndex,
                    &kCFTypeDictionaryKeyCallBacks,
                    &kCFTypeDictionaryValueCallBacks,
                )
            }
        }

        fn cf_dictionary_get_value(&self, dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef {
            // SAFETY: `dict` is a live CFDictionary returned by `SecItemCopyMatching` and `key`
            // is a live framework constant.
            unsafe { CFDictionaryGetValue(dict, key) }
        }

        fn cf_string_to_rust(&self, s: CFStringRef) -> String {
            if s.is_null() {
                return String::new();
            }
            // SAFETY: `s` is a live CFString; buffer is sized from CoreFoundation's UTF-8 bound.
            unsafe {
                let len = CFStringGetLength(s);
                if len <= 0 {
                    return String::new();
                }
                let max = CFStringGetMaximumSizeForEncoding(len, UTF8);
                let Some(size) = max.checked_add(1).filter(|&n| n > 0) else {
                    return String::new();
                };
                let mut buf = vec![0u8; size as usize];
                if CFStringGetCString(s, buf.as_mut_ptr(), size, UTF8) == 0 {
                    return String::new();
                }
                let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                buf.truncate(nul);
                String::from_utf8(buf).unwrap_or_default()
            }
        }

        fn cf_data_length(&self, d: CFDataRef) -> CFIndex {
            // SAFETY: `d` is a non-null CFData obtained from `result`.
            unsafe { CFDataGetLength(d) }
        }

        fn cf_data_copy_bytes(&self, d: CFDataRef, len: usize) -> Vec<u8> {
            // SAFETY: `d` is a non-null CFData with length `len > 0` checked by the caller.
            unsafe {
                let start = CFDataGetBytePtr(d);
                if start.is_null() {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(start, len).to_vec()
                }
            }
        }

        fn sec_item_update(&self, query: CFDictionaryRef, changes: CFDictionaryRef) -> OSStatus {
            // SAFETY: both dictionaries are live and non-null.
            unsafe { SecItemUpdate(query, changes) }
        }

        fn sec_item_add(&self, attributes: CFDictionaryRef) -> OSStatus {
            // SAFETY: `attributes` is a live, non-null dictionary; no output reference requested.
            unsafe { SecItemAdd(attributes, std::ptr::null_mut()) }
        }

        fn sec_item_copy_matching(&self, query: CFDictionaryRef) -> (OSStatus, CFTypeRef) {
            let mut result: CFTypeRef = std::ptr::null();
            // SAFETY: `query` is a live, non-null dictionary; on success `result` is +1 CF object.
            let code = unsafe { SecItemCopyMatching(query, &mut result) };
            (code, result)
        }

        fn sec_item_delete(&self, query: CFDictionaryRef) -> OSStatus {
            // SAFETY: `query` is a live, non-null dictionary.
            unsafe { SecItemDelete(query) }
        }
    }
}
