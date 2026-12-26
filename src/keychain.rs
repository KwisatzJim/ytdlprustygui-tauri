//! Only a status crosses back into the webview. Saved keys are used for manual
//! sound identification and opt-in audio tagging. Text searches never read them.
type Result<T> = std::result::Result<T, String>;
const UNAVAILABLE: &str =
    "Could not access the AcoustID key. Check your login Keychain or use a session key.";

const APP: &str = "application-key";
const USER: &str = "user-key";

fn account(user: Option<bool>) -> &'static str {
    if user == Some(true) { USER } else { APP }
}

fn validate<'a>(input: &'a str, account: &str) -> Result<&'a str> {
    let value = input.trim();
    if !(1..=128).contains(&value.len())
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err(if account == USER {
            "Enter a valid AcoustID user key."
        } else {
            "Enter a valid AcoustID application key."
        }
        .into());
    }
    Ok(value)
}

#[cfg(target_os = "macos")]
mod store {
    use super::*;
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };
    const SERVICE: &str = "com.jim.ytdlprustygui.acoustid";
    const NOT_FOUND: i32 = -25300;

    // Opening the tab should not request access to password data.
    pub fn status(account: &str) -> Result<&'static str> {
        use security_framework::item::{ItemClass, ItemSearchOptions};
        match ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(SERVICE)
            .account(account)
            .load_attributes(true)
            .search()
        {
            Ok(rows) => Ok(if rows.is_empty() { "empty" } else { "saved" }),
            Err(e) if e.code() == NOT_FOUND => Ok("empty"),
            Err(_) => Err(UNAVAILABLE.into()),
        }
    }
    pub fn read(account: &str) -> Result<Option<String>> {
        match get_generic_password(SERVICE, account) {
            Ok(bytes) => String::from_utf8(bytes)
                .map(Some)
                .map_err(|_| UNAVAILABLE.into()),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(_) => Err(UNAVAILABLE.into()),
        }
    }
    pub fn save(account: &str, key: &str) -> Result<()> {
        set_generic_password(SERVICE, account, key.as_bytes()).map_err(|_| UNAVAILABLE)?;
        if read(account)?.as_deref() != Some(key) {
            return Err("Could not verify the saved key.".into());
        }
        Ok(())
    }
    pub fn forget(account: &str) -> Result<()> {
        match delete_generic_password(SERVICE, account) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == NOT_FOUND => Ok(()),
            Err(_) => Err(UNAVAILABLE.into()),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod store {
    use super::*;
    pub fn status(_: &str) -> Result<&'static str> {
        Ok("unsupported")
    }
    const UNSUPPORTED: &str = "This platform supports session keys only.";
    pub fn read(_: &str) -> Result<Option<String>> {
        Err(UNSUPPORTED.into())
    }
    pub fn save(_: &str, _: &str) -> Result<()> {
        Err(UNSUPPORTED.into())
    }
    pub fn forget(_: &str) -> Result<()> {
        Err(UNSUPPORTED.into())
    }
}

fn serialized<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _lock = LOCK.lock().map_err(|_| UNAVAILABLE)?;
    work()
}
async fn access<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tauri::async_runtime::spawn_blocking(move || serialized(work))
        .await
        .map_err(|_| UNAVAILABLE)?
}
#[tauri::command]
pub async fn acoustid_status(user: Option<bool>) -> Result<&'static str> {
    access(move || store::status(account(user))).await
}
#[tauri::command]
pub async fn acoustid_save(api_key: String, user: Option<bool>) -> Result<()> {
    let account = account(user);
    access(move || store::save(account, validate(&api_key, account)?)).await
}
#[tauri::command]
pub async fn acoustid_forget(user: Option<bool>) -> Result<()> {
    access(move || store::forget(account(user))).await
}

pub(crate) struct Keys {
    pub application: String,
    pub user: String,
}

fn resolve(
    input: &str,
    saved: bool,
    account: &str,
    read: &impl Fn(&str) -> Result<Option<String>>,
) -> Result<String> {
    if !input.trim().is_empty() {
        return Ok(validate(input, account)?.to_owned());
    }
    let missing = if account == USER {
        "Enter your AcoustID user key."
    } else {
        "Enter your AcoustID application key."
    };
    if !saved {
        return Err(missing.into());
    }
    let key = read(account)?.ok_or(missing)?;
    Ok(validate(&key, account)?.to_owned())
}

fn resolve_keys(
    application: (&str, bool),
    user: (&str, bool),
    read: impl Fn(&str) -> Result<Option<String>>,
) -> Result<Option<Keys>> {
    if application.0.trim().is_empty() && !application.1 && user.0.trim().is_empty() && !user.1 {
        return Ok(None);
    }
    Ok(Some(Keys {
        application: resolve(application.0, application.1, APP, &read)?,
        user: resolve(user.0, user.1, USER, &read)?,
    }))
}

pub(crate) fn lookup_keys(application: (&str, bool), user: (&str, bool)) -> Result<Option<Keys>> {
    serialized(|| resolve_keys(application, user, store::read))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_queries_do_not_access_keychain() {
        assert!(
            resolve_keys(("", false), ("", false), |_| panic!())
                .unwrap()
                .is_none()
        );
        let keys = resolve_keys((" demo_key ", true), (" demo_user ", true), |_| panic!())
            .unwrap()
            .unwrap();
        assert_eq!(keys.application, "demo_key");
        assert_eq!(keys.user, "demo_user");
    }

    #[test]
    fn saved_keys_and_session_overrides_are_independent() {
        let keys = resolve_keys(("", true), ("temporary", false), |account| {
            assert_eq!(account, "application-key");
            Ok(Some("saved-app".into()))
        })
        .unwrap()
        .unwrap();
        assert_eq!(keys.application, "saved-app");
        assert_eq!(keys.user, "temporary");
        let keys = resolve_keys(("temporary", false), ("", true), |account| {
            assert_eq!(account, "user-key");
            Ok(Some("saved-user".into()))
        })
        .unwrap()
        .unwrap();
        assert_eq!(keys.user, "saved-user");
        assert_eq!(keys.application, "temporary");
    }

    #[test]
    fn saved_lookup_fails_closed() {
        assert!(resolve_keys(("", true), ("", true), |_| Ok(None)).is_err());
        assert!(resolve_keys(("", true), ("", true), |_| Err("cancelled".into())).is_err());
        let result = resolve_keys(("demo-key", false), ("", true), |_| Ok(None));
        assert_eq!(result.err().unwrap(), "Enter your AcoustID user key.");
        assert!(resolve_keys(("demo-key", false), ("", false), |_| panic!()).is_err());
        assert!(resolve_keys(("", false), ("demo-user", false), |_| panic!()).is_err());
    }
    #[test]
    fn invalid_input_never_appears_in_errors() {
        for key in [
            "   ",
            "private example",
            "example\nsecret",
            &"x".repeat(129),
        ] {
            assert_eq!(
                validate(key, APP).unwrap_err(),
                "Enter a valid AcoustID application key."
            );
            assert_eq!(
                validate(key, USER).unwrap_err(),
                "Enter a valid AcoustID user key."
            );
        }
    }
}
