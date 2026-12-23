//! The macOS reader behind the stored-ACL check (#12479).
//!
//! Why: [`super::acl_check`] judges ACL entries; something must read them
//! from the Keychain without reading an item's value, which is the call that
//! prompts.
//! What: [`OsAclSource`] lists generic-password items by attributes only
//! (`SecItemCopyMatching`, `kSecReturnAttributes`), finds each item's ref
//! (`kSecReturnRef`), and reads its ACL through public Security framework
//! calls declared below, each cited to its SDK header. No value is
//! requested, nothing is written, and no private API, `dlsym` or SPI is
//! used. The legacy ACL calls are `API_DEPRECATED("SecKeychain is
//! deprecated", macos(…, 10.10))` in C; the attribute is not carried into a
//! Rust `extern` block, so no `#[allow(deprecated)]` is needed here.
//! #12479 (owner ruling Dpe): trusted applications are read as paths
//! (`SecTrustedApplicationCopyData`), not as code-signing requirements.
//! Test: the throwaway-keychain live check in #12479; the judging logic is
//! `acl_check_tests.rs`.

use std::ffi::{OsStr, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::data::{CFData, CFDataRef};
use core_foundation::string::{CFString, CFStringRef};
use security_framework::item::{ItemClass, ItemSearchOptions, Limit, Reference, SearchResult};
use security_framework::os::macos::keychain::SecKeychain;

use super::acl_check::{AclEntry, AclSource};
use super::vault_blob::ItemId;

/// `SecAccessRef`, `SecACLRef`, `SecTrustedApplicationRef`,
/// `SecKeychainRef`, `SecKeychainItemRef`: CF objects.
type SecRef = *mut c_void;
/// MacTypes.h `OSStatus`.
type OSStatus = i32;

/// `kSecUnlockStateStatus` — SecKeychain.h, `SecKeychainStatus` bit 1.
const UNLOCKED: u32 = 1;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    /// SecKeychain.h: `OSStatus SecKeychainGetStatus(SecKeychainRef,
    /// SecKeychainStatus *)`.
    fn SecKeychainGetStatus(keychain: SecRef, status: *mut u32) -> OSStatus;
    /// SecKeychainItem.h: `OSStatus SecKeychainItemCopyAccess(
    /// SecKeychainItemRef, SecAccessRef *)`, CF_RETURNS_RETAINED.
    fn SecKeychainItemCopyAccess(item: SecRef, access: *mut SecRef) -> OSStatus;
    /// SecAccess.h: `OSStatus SecAccessCopyACLList(SecAccessRef,
    /// CFArrayRef *)`, CF_RETURNS_RETAINED.
    fn SecAccessCopyACLList(access: SecRef, acls: *mut CFArrayRef) -> OSStatus;
    /// SecACL.h: `CFArrayRef SecACLCopyAuthorizations(SecACLRef)`, retained.
    fn SecACLCopyAuthorizations(acl: SecRef) -> CFArrayRef;
    /// SecACL.h: `OSStatus SecACLCopyContents(SecACLRef, CFArrayRef *,
    /// CFStringRef *, SecKeychainPromptSelector *)`; a NULL application list
    /// means any application.
    fn SecACLCopyContents(
        acl: SecRef,
        apps: *mut CFArrayRef,
        description: *mut CFStringRef,
        prompt: *mut u16,
    ) -> OSStatus;
    /// SecTrustedApplication.h: `OSStatus SecTrustedApplicationCopyData(
    /// SecTrustedApplicationRef, CFDataRef *)`, CF_RETURNS_RETAINED.
    fn SecTrustedApplicationCopyData(app: SecRef, data: *mut CFDataRef) -> OSStatus;
    /// SecAccess.h: `extern const CFStringRef kSecACLAuthorizationAny`.
    static kSecACLAuthorizationAny: CFStringRef;
    /// SecAccess.h: `extern const CFStringRef kSecACLAuthorizationDecrypt`.
    static kSecACLAuthorizationDecrypt: CFStringRef;
}

/// A failed Security framework call, as fixed text with its status.
fn failed(call: &str, status: OSStatus) -> String {
    format!("{call} failed (OSStatus {status}); nothing was changed")
}

/// Take ownership of a retained CF object, or `None` for NULL.
fn owned(ptr: CFTypeRef) -> Option<CFType> {
    // SAFETY: every caller passes a CF_RETURNS_RETAINED result or NULL.
    (!ptr.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(ptr) })
}

/// One keychain, read by attributes and ACL only.
pub(crate) struct OsAclSource {
    keychain: SecKeychain,
}

impl OsAclSource {
    /// The keychain at `path`, or the default keychain; refused when locked,
    /// because a search of a locked keychain can ask for its password.
    pub(crate) fn open(path: Option<&Path>) -> Result<Self, String> {
        let keychain = match path {
            Some(path) => SecKeychain::open(path),
            None => SecKeychain::default(),
        }
        .map_err(|e| format!("the keychain did not open: {e}; nothing was changed"))?;
        let mut status = 0u32;
        // SAFETY: a live keychain ref and a valid out pointer.
        let rc =
            unsafe { SecKeychainGetStatus(keychain.as_concrete_TypeRef().cast(), &mut status) };
        if rc != 0 {
            return Err(failed("SecKeychainGetStatus", rc));
        }
        if status & UNLOCKED == 0 {
            return Err(
                "the keychain is locked; unlock it and run the check again; \
                        nothing was changed"
                    .to_string(),
            );
        }
        Ok(Self { keychain })
    }

    /// The ref of item `id`, found by attributes in this keychain only.
    fn item_ref(&self, id: &ItemId) -> Result<CFType, String> {
        let found = ItemSearchOptions::new()
            .keychains(std::slice::from_ref(&self.keychain))
            .class(ItemClass::generic_password())
            .service(&id.service)
            .account(&id.account)
            .load_refs(true)
            .limit(Limit::Max(1))
            .search()
            .map_err(|e| format!("the item search failed: {e}; nothing was changed"))?;
        match found.into_iter().next() {
            Some(SearchResult::Ref(Reference::KeychainItem(item))) => Ok(item.as_CFType()),
            _ => Err("the item was not found on its second search; nothing was changed".into()),
        }
    }
}

/// One ACL's decrypt flag and trusted-application paths.
fn entry(acl: SecRef) -> Result<AclEntry, String> {
    // SAFETY: `acl` is a live SecACLRef held by the caller's array.
    let auths = owned(unsafe { SecACLCopyAuthorizations(acl) } as CFTypeRef)
        .ok_or_else(|| "SecACLCopyAuthorizations returned nothing".to_string())?;
    // SAFETY: SecACLCopyAuthorizations returns a CFArray of CFStrings.
    let auths: CFArray<CFString> =
        unsafe { CFArray::wrap_under_get_rule(auths.as_CFTypeRef() as CFArrayRef) };
    // SAFETY: the framework's constant strings live for the process.
    let (any, decrypt) = unsafe {
        (
            CFString::wrap_under_get_rule(kSecACLAuthorizationAny),
            CFString::wrap_under_get_rule(kSecACLAuthorizationDecrypt),
        )
    };
    let decrypt = auths.iter().any(|a| *a == any || *a == decrypt);
    let mut apps: CFArrayRef = std::ptr::null();
    let mut description: CFStringRef = std::ptr::null();
    let mut prompt = 0u16;
    // SAFETY: valid out pointers; both results are retained or NULL.
    let rc = unsafe { SecACLCopyContents(acl, &mut apps, &mut description, &mut prompt) };
    let _description = owned(description as CFTypeRef);
    let apps = owned(apps as CFTypeRef);
    if rc != 0 {
        return Err(failed("SecACLCopyContents", rc));
    }
    let Some(apps) = apps else {
        return Ok(AclEntry {
            decrypt,
            apps: None,
        });
    };
    // SAFETY: the application list is a CFArray of SecTrustedApplicationRefs.
    let apps: CFArray<CFType> =
        unsafe { CFArray::wrap_under_get_rule(apps.as_CFTypeRef() as CFArrayRef) };
    let paths = apps
        .iter()
        .map(|app| app_path(app.as_CFTypeRef() as SecRef))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(AclEntry {
        decrypt,
        apps: Some(paths),
    })
}

/// A trusted application's path.
///
/// #12479 (owner ruling Dpe): the deprecated-but-public
/// `SecTrustedApplicationCopyData` gives the path only, not the
/// application's code-signing requirement; this check accepts that.
fn app_path(app: SecRef) -> Result<PathBuf, String> {
    let mut data: CFDataRef = std::ptr::null();
    // SAFETY: `app` is a live SecTrustedApplicationRef; valid out pointer.
    let rc = unsafe { SecTrustedApplicationCopyData(app, &mut data) };
    let data = owned(data as CFTypeRef);
    if rc != 0 {
        return Err(failed("SecTrustedApplicationCopyData", rc));
    }
    let data = data.ok_or_else(|| "SecTrustedApplicationCopyData returned nothing".to_string())?;
    // SAFETY: the result is a CFData.
    let data = unsafe { CFData::wrap_under_get_rule(data.as_CFTypeRef() as CFDataRef) };
    let bytes = data.bytes();
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    Ok(PathBuf::from(OsStr::from_bytes(&bytes[..end])))
}

impl AclSource for OsAclSource {
    fn items(&self) -> Result<Vec<ItemId>, String> {
        let found = ItemSearchOptions::new()
            .keychains(std::slice::from_ref(&self.keychain))
            .class(ItemClass::generic_password())
            .load_attributes(true)
            .limit(Limit::All)
            .search();
        let found = match found {
            Ok(found) => found,
            // errSecItemNotFound: an empty keychain.
            Err(e) if e.code() == -25300 => return Ok(Vec::new()),
            Err(e) => return Err(format!("the item list failed: {e}; nothing was changed")),
        };
        Ok(found
            .iter()
            .filter_map(SearchResult::simplify_dict)
            .filter_map(|attrs| Some(ItemId::new(attrs.get("svce")?, attrs.get("acct")?)))
            .collect())
    }

    fn acls(&self, id: &ItemId) -> Result<Vec<AclEntry>, String> {
        let item = self.item_ref(id)?;
        let mut access: SecRef = std::ptr::null_mut();
        // SAFETY: a live item ref; valid out pointer; result retained or NULL.
        let rc = unsafe { SecKeychainItemCopyAccess(item.as_CFTypeRef() as SecRef, &mut access) };
        let access = owned(access as CFTypeRef);
        if rc != 0 {
            return Err(failed("SecKeychainItemCopyAccess", rc));
        }
        let access =
            access.ok_or_else(|| "SecKeychainItemCopyAccess returned nothing".to_string())?;
        let mut list: CFArrayRef = std::ptr::null();
        // SAFETY: a live access ref; valid out pointer; result retained or NULL.
        let rc = unsafe { SecAccessCopyACLList(access.as_CFTypeRef() as SecRef, &mut list) };
        let list = owned(list as CFTypeRef);
        if rc != 0 {
            return Err(failed("SecAccessCopyACLList", rc));
        }
        let list = list.ok_or_else(|| "SecAccessCopyACLList returned nothing".to_string())?;
        // SAFETY: the ACL list is a CFArray of SecACLRefs, kept alive by `list`.
        let acls: CFArray<CFType> =
            unsafe { CFArray::wrap_under_get_rule(list.as_CFTypeRef() as CFArrayRef) };
        acls.iter()
            .map(|acl| entry(acl.as_CFTypeRef() as SecRef))
            .collect()
    }
}
