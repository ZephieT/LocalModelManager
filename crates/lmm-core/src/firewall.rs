//! Whether Windows lets other devices reach the LAN listener.
//!
//! The first time the program listens on a LAN address, Windows asks the user. Until they
//! allow it, or when the network is marked as public, connections from other devices are
//! dropped without a word: sharing looks fine here and simply doesn't answer there. The
//! manager never changes firewall rules; it only says what is missing.

/// "allowed", "not_allowed", or "unknown" when Windows doesn't say. None on systems
/// without this firewall.
pub async fn state(port: u16) -> Option<&'static str> {
    #[cfg(windows)]
    {
        let answer = tokio::task::spawn_blocking(move || allows(port)).await;
        Some(match answer {
            Ok(Ok(true)) => "allowed",
            Ok(Ok(false)) => "not_allowed",
            Ok(Err(e)) => {
                tracing::debug!("can't ask the Windows firewall: {e}");
                "unknown"
            }
            Err(_) => "unknown",
        })
    }
    #[cfg(not(windows))]
    {
        let _ = port;
        None
    }
}

/// Asks the firewall about this program on this port, for the kind of network the
/// computer is on now.
#[cfg(windows)]
fn allows(port: u16) -> windows::core::Result<bool> {
    use windows::core::BSTR;
    use windows::Win32::NetworkManagement::WindowsFirewall::{INetFwMgr, NetFwMgr, NET_FW_IP_PROTOCOL_TCP, NET_FW_IP_VERSION_V4};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
    use windows::Win32::System::Variant::VARIANT;

    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: balances the successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }

    let program = std::env::current_exe().unwrap_or_default();
    // SAFETY: COM is initialized on this thread before it is used and released after the
    // last interface (declared later, dropped earlier); the outputs are valid VARIANTs.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _com = Com;
        let firewall: INetFwMgr = CoCreateInstance(&NetFwMgr, None, CLSCTX_INPROC_SERVER)?;
        let (mut allowed, mut restricted) = (VARIANT::default(), VARIANT::default());
        firewall.IsPortAllowed(
            &BSTR::from(program.to_string_lossy().as_ref()),
            NET_FW_IP_VERSION_V4,
            i32::from(port),
            &BSTR::new(),
            NET_FW_IP_PROTOCOL_TCP,
            &mut allowed,
            &mut restricted,
        )?;
        bool::try_from(&allowed)
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn only_windows_has_an_answer() {
        let state = super::state(11500).await;
        if cfg!(windows) {
            assert!(matches!(state, Some("allowed" | "not_allowed" | "unknown")), "{state:?}");
        } else {
            assert_eq!(state, None);
        }
    }
}
