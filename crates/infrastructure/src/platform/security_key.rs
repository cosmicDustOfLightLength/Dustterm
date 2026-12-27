//! Security key through the WebAuthn service of Windows. Windows shows its own window and asks for
//! the PIN and the touch, so Dustterm never sees the PIN.

use std::sync::Arc;

use crate::vault::SecurityKey;

/// The security key of this computer; `None` where it is not supported yet.
pub fn system_security_key() -> Option<Arc<dyn SecurityKey>> {
    #[cfg(windows)]
    {
        windows_key::WindowsSecurityKey::find().map(|key| Arc::new(key) as Arc<dyn SecurityKey>)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
mod windows_key {
    use std::{ffi::c_void, ptr, slice};

    use windows_sys::{
        Win32::{
            Foundation::{HWND, LPARAM},
            Networking::WindowsWebServices::*,
            System::Threading::GetCurrentProcessId,
            UI::WindowsAndMessaging::{
                EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
            },
        },
        core::{BOOL, HRESULT, PCWSTR, w},
    };
    use zeroize::{Zeroize, Zeroizing};

    use crate::vault::{KeySecret, SecurityKey, SecurityKeyError};

    const TIMEOUT_MS: u32 = 60_000;
    /// Name of the entry on the key. Changing it makes every protected vault unreadable.
    const RP_ID: PCWSTR = w!("dustterm.local");
    const CANCELLED: HRESULT = 0x8007_04C7_u32 as i32;
    const NTE_USER_CANCELLED: HRESULT = 0x8009_0036_u32 as i32;
    const NTE_NOT_SUPPORTED: HRESULT = 0x8009_0029_u32 as i32;

    pub(super) struct WindowsSecurityKey;

    impl WindowsSecurityKey {
        /// hmac-secret for programs came with version 4 of the interface.
        pub(super) fn find() -> Option<Self> {
            // SAFETY: The call takes no arguments and only returns a number.
            (unsafe { WebAuthNGetApiVersionNumber() } >= WEBAUTHN_API_VERSION_4).then_some(Self)
        }
    }

    impl SecurityKey for WindowsSecurityKey {
        fn register(&self) -> Result<Vec<u8>, SecurityKeyError> {
            let mut user = random()?;
            let rp = WEBAUTHN_RP_ENTITY_INFORMATION {
                dwVersion: WEBAUTHN_RP_ENTITY_INFORMATION_CURRENT_VERSION,
                pwszId: RP_ID,
                pwszName: w!("Dustterm"),
                pwszIcon: ptr::null(),
            };
            let user = WEBAUTHN_USER_ENTITY_INFORMATION {
                dwVersion: WEBAUTHN_USER_ENTITY_INFORMATION_CURRENT_VERSION,
                cbId: user.len() as u32,
                pbId: user.as_mut_ptr(),
                pwszName: w!("Dustterm password vault"),
                pwszIcon: ptr::null(),
                pwszDisplayName: w!("Dustterm password vault"),
            };
            let mut algorithm = WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
                dwVersion: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
                pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
                lAlg: WEBAUTHN_COSE_ALGORITHM_ECDSA_P256_WITH_SHA256,
            };
            let algorithms = WEBAUTHN_COSE_CREDENTIAL_PARAMETERS {
                cCredentialParameters: 1,
                pCredentialParameters: &mut algorithm,
            };
            let mut request = client_data("webauthn.create")?;
            let data = client_data_info(&mut request);
            let mut wanted: BOOL = 1;
            let mut extension = WEBAUTHN_EXTENSION {
                pwszExtensionIdentifier: WEBAUTHN_EXTENSIONS_IDENTIFIER_HMAC_SECRET,
                cbExtension: size_of::<BOOL>() as u32,
                pvExtension: (&raw mut wanted).cast::<c_void>(),
            };
            let options = WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS {
                dwVersion: WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_3,
                dwTimeoutMilliseconds: TIMEOUT_MS,
                Extensions: WEBAUTHN_EXTENSIONS {
                    cExtensions: 1,
                    pExtensions: &mut extension,
                },
                dwAuthenticatorAttachment: WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM,
                bRequireResidentKey: 0,
                dwUserVerificationRequirement: WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
                dwAttestationConveyancePreference: WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_NONE,
                ..Default::default()
            };
            let mut answer = ptr::null_mut();
            // SAFETY: Every pointer refers to a value above that outlives the call; the answer is
            // freed below.
            let result = unsafe {
                WebAuthNAuthenticatorMakeCredential(
                    own_window(),
                    &rp,
                    &user,
                    &algorithms,
                    &data,
                    &options,
                    &mut answer,
                )
            };
            check(result)?;
            if answer.is_null() {
                return Err(SecurityKeyError::Failed(0));
            }
            // SAFETY: The call succeeded, so the answer and the lists in it are valid until freed.
            let (id, has_secret) = unsafe {
                let answer = &*answer;
                let id = bytes(answer.pbCredentialId, answer.cbCredentialId);
                let has_secret = answer.dwVersion < 2
                    || extensions(&answer.Extensions).iter().any(|extension| {
                        same_text(
                            extension.pwszExtensionIdentifier,
                            WEBAUTHN_EXTENSIONS_IDENTIFIER_HMAC_SECRET,
                        ) && extension.cbExtension as usize == size_of::<BOOL>()
                            && !extension.pvExtension.is_null()
                            && extension.pvExtension.cast::<BOOL>().read_unaligned() != 0
                    });
                (id, has_secret)
            };
            // SAFETY: The answer came from the call above and is freed once.
            unsafe { WebAuthNFreeCredentialAttestation(answer) };
            if !has_secret || id.is_empty() {
                return Err(SecurityKeyError::Unsupported);
            }
            Ok(id)
        }

        fn secret(
            &self,
            credential: &[u8],
            salt: &[u8; 32],
        ) -> Result<KeySecret, SecurityKeyError> {
            let mut credential = credential.to_vec();
            let mut salt = *salt;
            let mut request = client_data("webauthn.get")?;
            let data = client_data_info(&mut request);
            let mut allowed = WEBAUTHN_CREDENTIAL_EX {
                dwVersion: WEBAUTHN_CREDENTIAL_EX_CURRENT_VERSION,
                cbId: credential.len() as u32,
                pbId: credential.as_mut_ptr(),
                pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
                dwTransports: 0,
            };
            let mut allowed_list = [&raw mut allowed];
            let mut allowed = WEBAUTHN_CREDENTIAL_LIST {
                cCredentials: 1,
                ppCredentials: allowed_list.as_mut_ptr(),
            };
            let mut value = WEBAUTHN_HMAC_SECRET_SALT {
                cbFirst: salt.len() as u32,
                pbFirst: salt.as_mut_ptr(),
                cbSecond: 0,
                pbSecond: ptr::null_mut(),
            };
            let mut values = WEBAUTHN_HMAC_SECRET_SALT_VALUES {
                pGlobalHmacSalt: &mut value,
                cCredWithHmacSecretSaltList: 0,
                pCredWithHmacSecretSaltList: ptr::null_mut(),
            };
            let options = WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS {
                dwVersion: WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_6,
                dwTimeoutMilliseconds: TIMEOUT_MS,
                dwAuthenticatorAttachment: WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM,
                dwUserVerificationRequirement: WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
                // The stored value goes to the key unchanged, so other systems get the same secret.
                dwFlags: WEBAUTHN_AUTHENTICATOR_HMAC_SECRET_VALUES_FLAG,
                pAllowCredentialList: &mut allowed,
                pHmacSecretSaltValues: &mut values,
                ..Default::default()
            };
            let mut answer = ptr::null_mut();
            // SAFETY: Every pointer refers to a value above that outlives the call; the answer is
            // freed below.
            let result = unsafe {
                WebAuthNAuthenticatorGetAssertion(own_window(), RP_ID, &data, &options, &mut answer)
            };
            check(result)?;
            if answer.is_null() {
                return Err(SecurityKeyError::Failed(0));
            }
            let mut secret: KeySecret = Zeroizing::new([0; 32]);
            // SAFETY: The call succeeded, so the answer is valid until freed; pHmacSecret exists
            // from version 3 on. The copy inside the answer is cleared before it is freed.
            let found = unsafe {
                let answer = &*answer;
                let found = answer.dwVersion >= 3
                    && !answer.pHmacSecret.is_null()
                    && (*answer.pHmacSecret).cbFirst == 32
                    && !(*answer.pHmacSecret).pbFirst.is_null();
                if found {
                    let source = slice::from_raw_parts_mut((*answer.pHmacSecret).pbFirst, 32);
                    secret.copy_from_slice(source);
                    source.zeroize();
                }
                found
            };
            // SAFETY: The answer came from the call above and is freed once.
            unsafe { WebAuthNFreeAssertion(answer) };
            if found {
                Ok(secret)
            } else {
                Err(SecurityKeyError::Unsupported)
            }
        }
    }

    fn check(result: HRESULT) -> Result<(), SecurityKeyError> {
        match result {
            0.. => Ok(()),
            CANCELLED | NTE_USER_CANCELLED => Err(SecurityKeyError::Cancelled),
            NTE_NOT_SUPPORTED => Err(SecurityKeyError::Unsupported),
            code => Err(SecurityKeyError::Failed(code)),
        }
    }

    fn random() -> Result<[u8; 32], SecurityKeyError> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| SecurityKeyError::Failed(0))?;
        Ok(bytes)
    }

    /// The request text that WebAuthn expects. Nobody checks the signature, only the secret counts.
    fn client_data(kind: &str) -> Result<Vec<u8>, SecurityKeyError> {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        let challenge = URL_SAFE_NO_PAD.encode(random()?);
        Ok(format!(
            r#"{{"type":"{kind}","challenge":"{challenge}","origin":"https://dustterm.local","crossOrigin":false}}"#
        )
        .into_bytes())
    }

    fn client_data_info(json: &mut [u8]) -> WEBAUTHN_CLIENT_DATA {
        WEBAUTHN_CLIENT_DATA {
            dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cbClientDataJSON: json.len() as u32,
            pbClientDataJSON: json.as_mut_ptr(),
            pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        }
    }

    /// SAFETY: `data` has to point to `length` readable bytes, or be null.
    unsafe fn bytes(data: *const u8, length: u32) -> Vec<u8> {
        if data.is_null() {
            Vec::new()
        } else {
            // SAFETY: Guaranteed by the caller.
            unsafe { slice::from_raw_parts(data, length as usize) }.to_vec()
        }
    }

    /// SAFETY: The list has to come from a successful WebAuthn call and not be freed yet.
    unsafe fn extensions(list: &WEBAUTHN_EXTENSIONS) -> &[WEBAUTHN_EXTENSION] {
        if list.pExtensions.is_null() {
            &[]
        } else {
            // SAFETY: Guaranteed by the caller.
            unsafe { slice::from_raw_parts(list.pExtensions, list.cExtensions as usize) }
        }
    }

    /// SAFETY: Both texts have to be null or end with a zero.
    unsafe fn same_text(left: PCWSTR, right: PCWSTR) -> bool {
        if left.is_null() || right.is_null() {
            return false;
        }
        (0..).find_map(|index| {
            // SAFETY: Reading stops at the first difference or at the zero that ends both texts.
            let (left, right) = unsafe { (*left.add(index), *right.add(index)) };
            if left != right {
                Some(false)
            } else {
                (left == 0).then_some(true)
            }
        })
        .unwrap_or(false)
    }

    /// The window of Dustterm that Windows places its question over.
    fn own_window() -> HWND {
        unsafe extern "system" fn keep_own(window: HWND, found: LPARAM) -> BOOL {
            // SAFETY: `found` is the address of the local variable below, valid during EnumWindows.
            unsafe {
                if belongs_to_us(window) && IsWindowVisible(window) != 0 {
                    *(found as *mut HWND) = window;
                    return 0;
                }
            }
            1
        }
        // SAFETY: These calls only read window data; the callback gets a pointer to a live variable.
        unsafe {
            let front = GetForegroundWindow();
            if belongs_to_us(front) {
                return front;
            }
            let mut found: HWND = ptr::null_mut();
            EnumWindows(Some(keep_own), (&raw mut found) as LPARAM);
            if found.is_null() { front } else { found }
        }
    }

    fn belongs_to_us(window: HWND) -> bool {
        let mut process = 0;
        // SAFETY: An invalid window only makes the call return zero; `process` is writable.
        unsafe {
            GetWindowThreadProcessId(window, &mut process);
            process == GetCurrentProcessId()
        }
    }
}
