use normie_core::credentials::{CredentialStore, CredentialStoreError};
use normie_ios::keychain::{
    CFDataRef, CFDictionaryRef, CFIndex, CFStringRef, CFTypeRef, ERR_SEC_INTERACTION_NOT_ALLOWED,
    ERR_SEC_ITEM_NOT_FOUND, IosKeychainCredentialStore, KeychainConstants, KeychainOps, OSStatus,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const BOOL_TRUE_PTR: CFTypeRef = 0x1001 as CFTypeRef;
const CLASS_PTR: CFStringRef = 0x2001 as CFStringRef;
const CLASS_GENERIC_PW_PTR: CFStringRef = 0x2002 as CFStringRef;
const ATTR_SERVICE_PTR: CFStringRef = 0x2003 as CFStringRef;
const ATTR_ACCOUNT_PTR: CFStringRef = 0x2004 as CFStringRef;
const ATTR_ACCESSIBLE_PTR: CFStringRef = 0x2005 as CFStringRef;
const ATTR_AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY_PTR: CFStringRef = 0x2006 as CFStringRef;
const VALUE_DATA_PTR: CFStringRef = 0x2007 as CFStringRef;
const RETURN_DATA_PTR: CFStringRef = 0x2008 as CFStringRef;
const RETURN_ATTRS_PTR: CFStringRef = 0x2009 as CFStringRef;
const MATCH_LIMIT_PTR: CFStringRef = 0x200A as CFStringRef;
const MATCH_LIMIT_ONE_PTR: CFStringRef = 0x200B as CFStringRef;
const MATCH_LIMIT_ALL_PTR: CFStringRef = 0x200C as CFStringRef;

#[derive(Clone, Debug)]
enum FakeObj {
    Str(String),
    Data(Vec<u8>),
    Dict(Vec<(usize, usize)>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedEntry {
    account: String,
    secret: Vec<u8>,
    accessible: usize,
}

#[derive(Default)]
struct FakeState {
    next_id: usize,
    objects: BTreeMap<usize, FakeObj>,
    items: BTreeMap<String, RecordedEntry>,
    add_dicts: Vec<Vec<(usize, usize)>>,
    update_changes_dicts: Vec<Vec<(usize, usize)>>,
    force_read_status: Option<OSStatus>,
    force_write_status: Option<OSStatus>,
}

struct FakeKeychain {
    state: Mutex<FakeState>,
    ios_delete_mode: bool,
}

impl FakeKeychain {
    fn new(ios_delete_mode: bool) -> Self {
        Self {
            state: Mutex::new(FakeState {
                next_id: 0x10_000,
                ..FakeState::default()
            }),
            ios_delete_mode,
        }
    }

    fn alloc(&self, obj: FakeObj) -> CFTypeRef {
        let mut g = self.state.lock().unwrap();
        g.next_id += 1;
        let id = g.next_id;
        g.objects.insert(id, obj);
        id as CFTypeRef
    }

    fn str_of(g: &FakeState, ptr: usize) -> String {
        match g.objects.get(&ptr) {
            Some(FakeObj::Str(s)) => s.clone(),
            _ => panic!("expected CFString at {ptr:#x}"),
        }
    }

    fn data_of(g: &FakeState, ptr: usize) -> Vec<u8> {
        match g.objects.get(&ptr) {
            Some(FakeObj::Data(d)) => d.clone(),
            _ => panic!("expected CFData at {ptr:#x}"),
        }
    }

    fn dict_of(g: &FakeState, ptr: CFTypeRef) -> Vec<(usize, usize)> {
        match g.objects.get(&(ptr as usize)) {
            Some(FakeObj::Dict(pairs)) => pairs.clone(),
            _ => panic!("expected CFDictionary at {ptr:?}"),
        }
    }
}

impl KeychainOps for FakeKeychain {
    fn constants(&self) -> KeychainConstants {
        KeychainConstants {
            k_bool_true: BOOL_TRUE_PTR,
            k_class: CLASS_PTR,
            k_class_generic_password: CLASS_GENERIC_PW_PTR,
            k_attr_service: ATTR_SERVICE_PTR,
            k_attr_account: ATTR_ACCOUNT_PTR,
            k_attr_accessible: ATTR_ACCESSIBLE_PTR,
            k_attr_accessible_after_first_unlock_this_device_only:
                ATTR_AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY_PTR,
            k_value_data: VALUE_DATA_PTR,
            k_return_data: RETURN_DATA_PTR,
            k_return_attributes: RETURN_ATTRS_PTR,
            k_match_limit: MATCH_LIMIT_PTR,
            k_match_limit_one: MATCH_LIMIT_ONE_PTR,
            k_match_limit_all: (!self.ios_delete_mode).then_some(MATCH_LIMIT_ALL_PTR),
        }
    }

    fn cf_release(&self, cf: CFTypeRef) {
        self.state.lock().unwrap().objects.remove(&(cf as usize));
    }

    fn cf_string_create(&self, bytes: &[u8]) -> CFStringRef {
        let s = String::from_utf8(bytes.to_vec()).unwrap();
        self.alloc(FakeObj::Str(s))
    }

    fn cf_data_create(&self, bytes: &[u8]) -> CFDataRef {
        self.alloc(FakeObj::Data(bytes.to_vec()))
    }

    fn cf_dictionary_create(&self, keys: &[CFTypeRef], values: &[CFTypeRef]) -> CFDictionaryRef {
        let pairs = keys
            .iter()
            .zip(values.iter())
            .map(|(k, v)| (*k as usize, *v as usize))
            .collect();
        self.alloc(FakeObj::Dict(pairs))
    }

    fn cf_dictionary_get_value(&self, dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef {
        let g = self.state.lock().unwrap();
        let pairs = Self::dict_of(&g, dict);
        pairs
            .into_iter()
            .find(|(k, _)| *k == key as usize)
            .map_or(std::ptr::null(), |(_, v)| v as CFTypeRef)
    }

    fn cf_string_to_rust(&self, s: CFStringRef) -> String {
        let g = self.state.lock().unwrap();
        Self::str_of(&g, s as usize)
    }

    fn cf_data_length(&self, d: CFDataRef) -> CFIndex {
        let g = self.state.lock().unwrap();
        Self::data_of(&g, d as usize).len() as CFIndex
    }

    fn cf_data_copy_bytes(&self, d: CFDataRef, len: usize) -> Vec<u8> {
        let g = self.state.lock().unwrap();
        Self::data_of(&g, d as usize)[..len].to_vec()
    }

    fn sec_item_update(&self, query: CFDictionaryRef, changes: CFDictionaryRef) -> OSStatus {
        let mut g = self.state.lock().unwrap();
        if let Some(status) = g.force_write_status {
            return status;
        }
        let q = Self::dict_of(&g, query);
        let c = Self::dict_of(&g, changes);
        g.update_changes_dicts.push(c.clone());
        let service_ptr = q
            .iter()
            .find(|(k, _)| *k == ATTR_SERVICE_PTR as usize)
            .unwrap()
            .1;
        let service = Self::str_of(&g, service_ptr);
        if !g.items.contains_key(&service) {
            return ERR_SEC_ITEM_NOT_FOUND;
        }
        let acct_ptr = c
            .iter()
            .find(|(k, _)| *k == ATTR_ACCOUNT_PTR as usize)
            .unwrap()
            .1;
        let data_ptr = c
            .iter()
            .find(|(k, _)| *k == VALUE_DATA_PTR as usize)
            .unwrap()
            .1;
        let acc = c
            .iter()
            .find(|(k, _)| *k == ATTR_ACCESSIBLE_PTR as usize)
            .map(|(_, v)| *v)
            .unwrap_or(0);
        let account = Self::str_of(&g, acct_ptr);
        let secret = Self::data_of(&g, data_ptr);
        g.items.insert(
            service,
            RecordedEntry {
                account,
                secret,
                accessible: acc,
            },
        );
        0
    }

    fn sec_item_add(&self, attributes: CFDictionaryRef) -> OSStatus {
        let mut g = self.state.lock().unwrap();
        if let Some(status) = g.force_write_status {
            return status;
        }
        let a = Self::dict_of(&g, attributes);
        g.add_dicts.push(a.clone());
        let service_ptr = a
            .iter()
            .find(|(k, _)| *k == ATTR_SERVICE_PTR as usize)
            .unwrap()
            .1;
        let acct_ptr = a
            .iter()
            .find(|(k, _)| *k == ATTR_ACCOUNT_PTR as usize)
            .unwrap()
            .1;
        let data_ptr = a
            .iter()
            .find(|(k, _)| *k == VALUE_DATA_PTR as usize)
            .unwrap()
            .1;
        let acc = a
            .iter()
            .find(|(k, _)| *k == ATTR_ACCESSIBLE_PTR as usize)
            .map(|(_, v)| *v)
            .unwrap_or(0);
        let service = Self::str_of(&g, service_ptr);
        let account = Self::str_of(&g, acct_ptr);
        let secret = Self::data_of(&g, data_ptr);
        g.items.insert(
            service,
            RecordedEntry {
                account,
                secret,
                accessible: acc,
            },
        );
        0
    }

    fn sec_item_copy_matching(&self, query: CFDictionaryRef) -> (OSStatus, CFTypeRef) {
        let mut g = self.state.lock().unwrap();
        if let Some(status) = g.force_read_status {
            return (status, std::ptr::null());
        }
        let q = Self::dict_of(&g, query);
        let service_ptr = q
            .iter()
            .find(|(k, _)| *k == ATTR_SERVICE_PTR as usize)
            .unwrap()
            .1;
        let service = Self::str_of(&g, service_ptr);
        let Some(entry) = g.items.get(&service).cloned() else {
            return (ERR_SEC_ITEM_NOT_FOUND, std::ptr::null());
        };
        g.next_id += 1;
        let acct_id = g.next_id;
        g.objects.insert(acct_id, FakeObj::Str(entry.account));
        g.next_id += 1;
        let data_id = g.next_id;
        g.objects.insert(data_id, FakeObj::Data(entry.secret));
        g.next_id += 1;
        let dict_id = g.next_id;
        g.objects.insert(
            dict_id,
            FakeObj::Dict(vec![
                (ATTR_ACCOUNT_PTR as usize, acct_id),
                (VALUE_DATA_PTR as usize, data_id),
            ]),
        );
        (0, dict_id as CFTypeRef)
    }

    fn sec_item_delete(&self, query: CFDictionaryRef) -> OSStatus {
        let mut g = self.state.lock().unwrap();
        let q = Self::dict_of(&g, query);
        if self.ios_delete_mode {
            assert!(
                !q.iter().any(|(k, _)| *k == MATCH_LIMIT_PTR as usize),
                "iOS SecItemDelete must omit kSecMatchLimit"
            );
        }
        let service_ptr = q
            .iter()
            .find(|(k, _)| *k == ATTR_SERVICE_PTR as usize)
            .unwrap()
            .1;
        let service = Self::str_of(&g, service_ptr);
        if g.items.remove(&service).is_some() {
            0
        } else {
            ERR_SEC_ITEM_NOT_FOUND
        }
    }
}

#[test]
fn write_and_update_set_after_first_unlock_this_device_only() {
    let ops = Arc::new(FakeKeychain::new(true));
    let store = IosKeychainCredentialStore::with_ops(ops.clone());
    let service = "dev.normie.app.account.icloud:ada@icloud.com@imap.mail.me.com";

    // Initial write -> SecItemAdd must carry kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
    store
        .write(service, "ada@icloud.com", br#"{"password":"p1"}"#)
        .unwrap();

    {
        let g = ops.state.lock().unwrap();
        assert_eq!(g.add_dicts.len(), 1);
        assert!(g.add_dicts[0].contains(&(
            ATTR_ACCESSIBLE_PTR as usize,
            ATTR_AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY_PTR as usize
        )));
        assert_eq!(
            g.items.get(service).unwrap().accessible,
            ATTR_AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY_PTR as usize
        );
    }

    // Read back
    let cred = store.read(service).unwrap().expect("credential present");
    assert_eq!(cred.account, "ada@icloud.com");
    assert_eq!(cred.secret(), br#"{"password":"p1"}"#);

    // Update existing item -> SecItemUpdate changes dict must also carry AfterFirstUnlockThisDeviceOnly
    store
        .write(service, "ada@icloud.com", br#"{"password":"p2"}"#)
        .unwrap();
    {
        let g = ops.state.lock().unwrap();
        assert_eq!(g.add_dicts.len(), 1, "update should not re-add");
        assert_eq!(g.update_changes_dicts.len(), 2);
        assert!(g.update_changes_dicts[1].contains(&(
            ATTR_ACCESSIBLE_PTR as usize,
            ATTR_AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY_PTR as usize
        )));
    }
    let updated = store.read(service).unwrap().unwrap();
    assert_eq!(updated.secret(), br#"{"password":"p2"}"#);

    // Delete & verify gone
    store.delete(service).unwrap();
    assert_eq!(store.read(service).unwrap(), None);
    // Deleting missing item is a clean no-op
    store.delete(service).unwrap();
}

#[test]
fn maps_locked_keychain_and_invalid_inputs() {
    let ops = Arc::new(FakeKeychain::new(true));
    let store = IosKeychainCredentialStore::with_ops(ops.clone());

    assert!(matches!(
        store.write("", "acct", b"pw"),
        Err(CredentialStoreError::Invalid(_))
    ));
    assert!(matches!(
        store.write("svc\0bad", "acct", b"pw"),
        Err(CredentialStoreError::Invalid(_))
    ));
    assert!(matches!(
        store.read(""),
        Err(CredentialStoreError::Invalid(_))
    ));
    assert!(matches!(
        store.delete(""),
        Err(CredentialStoreError::Invalid(_))
    ));

    ops.state.lock().unwrap().force_read_status = Some(ERR_SEC_INTERACTION_NOT_ALLOWED);
    assert_eq!(
        store.read("dev.normie.app.account.x"),
        Err(CredentialStoreError::Denied)
    );
}
