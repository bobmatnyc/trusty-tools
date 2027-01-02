//! Renewal, concurrent refresh, refusal, expiry and recovery, with every
//! failure arm leaving the state where it was (Db3).

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;

use chrono::Duration;

use super::{FakeOidc, Fixture, Recording, device_start, grant, mode_of, t0, token};
use crate::aws_signin::SignInError;
use crate::aws_signin::board::{Board, BoardStore, PendingFlow};
use crate::aws_signin::channel::{FlowOutcome, Notice};
use crate::aws_signin::flow::OwnerStart;
use crate::aws_signin::keeper::{Clock as _, Freshness, LapseAction, decide};
use crate::aws_signin::oidc::{OidcError, classify};
use crate::aws_signin::settings::SelfStart;

fn needed(f: &Result<Freshness, SignInError>) -> bool {
    matches!(f, Ok(Freshness::SignInNeeded { .. }))
}

async fn flow_of(keepers: &[&Arc<crate::aws_signin::keeper::SignInKeeper>]) -> FlowOutcome {
    let handle = keepers
        .iter()
        .find_map(|k| k.take_flow())
        .expect("one keeper started the flow");
    handle
        .await
        .expect("the flow task")
        .expect("the flow result")
}

#[tokio::test]
async fn a_token_near_expiry_is_refreshed_before_the_sdk_would() {
    let fx = Fixture::new(SelfStart::Notify);
    // 8 minutes left: inside ta's 10-minute margin, outside the SDK's 5.
    fx.seed(&token(t0() + Duration::minutes(8), true));
    let keeper = fx.keeper();

    let fresh = keeper.ensure_fresh().await.expect("fresh");

    let expected = t0() + Duration::seconds(3600);
    assert_eq!(
        fresh,
        Freshness::Fresh {
            expires_at: expected
        }
    );
    assert_eq!(FakeOidc::count(&fx.oidc.refreshes), 1);
    let cached = fx.cached().expect("a token");
    assert_eq!(cached.expires_at, expected);
    assert_eq!(cached.access_token, "refreshed-access");
    assert_eq!(cached.refresh_token.as_deref(), Some("rotated-refresh"));
    assert_eq!(mode_of(&fx.cache_file), 0o600);

    // Now well clear of the margin: no second refresh.
    keeper.ensure_fresh().await.expect("fresh");
    assert_eq!(FakeOidc::count(&fx.oidc.refreshes), 1);
    assert!(fx.channel.kinds().is_empty());
}

#[tokio::test]
async fn two_assistants_make_one_refresh() {
    let oidc = FakeOidc {
        refresh_delay_ms: 150,
        ..FakeOidc::plain()
    };
    let fx = Fixture::with_oidc(SelfStart::Notify, oidc);
    fx.seed(&token(t0() + Duration::minutes(3), true));
    let (izzie, cto) = (fx.keeper(), fx.keeper());

    let (a, b) = tokio::join!(izzie.ensure_fresh(), cto.ensure_fresh());

    let expected = Freshness::Fresh {
        expires_at: t0() + Duration::seconds(3600),
    };
    assert_eq!(a.expect("izzie"), expected);
    assert_eq!(b.expect("cto"), expected);
    assert_eq!(
        FakeOidc::count(&fx.oidc.refreshes),
        1,
        "one refresh for both"
    );
}

#[tokio::test]
async fn an_ended_session_is_sign_in_needed_with_one_notice() {
    let fx = Fixture::new(SelfStart::Notify);
    *fx.oidc.refresh_answer.lock().expect("lock") = Err(OidcError::InvalidGrant);
    let seeded = token(t0() - Duration::minutes(1), true);
    fx.seed(&seeded);
    let (izzie, cto) = (fx.keeper(), fx.keeper());

    for _ in 0..2 {
        let (a, b) = tokio::join!(izzie.ensure_fresh(), cto.ensure_fresh());
        assert!(needed(&a), "{a:?}");
        assert!(needed(&b), "{b:?}");
    }

    assert_eq!(
        fx.channel.kinds(),
        vec!["sign_in_needed"],
        "one notice per lapse"
    );
    let board = fx.board();
    assert!(board.lapsed);
    assert_eq!(board.lapse, 1);
    assert_eq!(fx.cached(), Some(seeded), "the cache is unchanged");
    assert_eq!(
        FakeOidc::count(&fx.oidc.refreshes),
        1,
        "no refresh per ask once lapsed"
    );
}

#[tokio::test]
async fn an_expired_token_that_cannot_refresh_is_sign_in_needed() {
    let fx = Fixture::new(SelfStart::Off);
    fx.seed(&token(t0() - Duration::seconds(1), false));
    let keeper = fx.keeper();

    let result = keeper.ensure_fresh().await;

    assert!(needed(&result), "{result:?}");
    assert!(fx.channel.kinds().is_empty(), "`off` only reports");
    assert_eq!(FakeOidc::count(&fx.oidc.refreshes), 0);
    assert!(keeper.take_flow().is_none());
}

// Red first: at 52b62e9bd1 `classify` made `InternalServerException` a
// `Refused` (oidc.rs:226) and `ends_session` counted every `Refused`
// (oidc.rs:125), so the arm at keeper.rs:180 lapsed a valid token.
#[tokio::test]
async fn a_server_error_on_refresh_keeps_the_token() {
    let fx = Fixture::new(SelfStart::Notify);
    *fx.oidc.refresh_answer.lock().expect("lock") = Err(classify(
        500,
        Some("InternalServerException"),
        &serde_json::Value::Null,
    ));
    let near = token(t0() + Duration::minutes(4), true);
    fx.seed(&near);
    let keeper = fx.keeper();

    let still = keeper
        .ensure_fresh()
        .await
        .expect("the token is still valid");

    assert_eq!(
        still,
        Freshness::Fresh {
            expires_at: near.expires_at
        }
    );
    let board = fx.board();
    assert_eq!(board.rejected_expiry, None, "the token is not refused");
    assert!(!board.lapsed);
    assert_eq!(board.lapse, 0);
    assert!(fx.channel.kinds().is_empty());
    assert_eq!(fx.cached(), Some(near));
}

#[tokio::test]
async fn a_refresh_lost_in_transit_changes_no_state() {
    let fx = Fixture::new(SelfStart::Notify);
    *fx.oidc.refresh_answer.lock().expect("lock") =
        Err(OidcError::Transport("connection reset".into()));
    let near = token(t0() + Duration::minutes(4), true);
    fx.seed(&near);
    let keeper = fx.keeper();

    let still = keeper
        .ensure_fresh()
        .await
        .expect("the token is still valid");
    assert_eq!(
        still,
        Freshness::Fresh {
            expires_at: near.expires_at
        }
    );
    assert_eq!(fx.cached(), Some(near.clone()));
    assert!(!fx.board().lapsed);

    fx.clock.advance(5 * 60);
    let failed = keeper.ensure_fresh().await;
    assert!(
        matches!(failed, Err(SignInError::Oidc(OidcError::Transport(_)))),
        "{failed:?}"
    );
    assert!(!fx.board().lapsed, "a transport failure is not a lapse");
    assert_eq!(fx.board().lapse, 0);
    assert!(fx.channel.kinds().is_empty());
    assert_eq!(fx.cached(), Some(near));
}

#[tokio::test]
async fn a_refresh_whose_write_fails_is_not_fresh() {
    if unsafe { libc::geteuid() } == 0 {
        return; // root ignores the mode this test relies on
    }
    let fx = Fixture::new(SelfStart::Notify);
    let seeded = token(t0() + Duration::minutes(2), true);
    fx.seed(&seeded);
    let dir = fx.cache_file.parent().expect("cache dir").to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let keeper = fx.keeper();

    let result = keeper.ensure_fresh().await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");

    assert!(matches!(result, Err(SignInError::Io { .. })), "{result:?}");
    assert_eq!(fx.cached(), Some(seeded), "the old token stays");
}

#[tokio::test]
async fn an_insecure_cache_file_is_refused_before_any_refresh() {
    let fx = Fixture::new(SelfStart::Notify);
    fx.seed(&token(t0() + Duration::minutes(2), true));
    std::fs::set_permissions(&fx.cache_file, std::fs::Permissions::from_mode(0o644))
        .expect("chmod");

    let result = fx.keeper().ensure_fresh().await;

    assert!(
        matches!(result, Err(SignInError::InsecurePermissions { .. })),
        "{result:?}"
    );
    assert_eq!(FakeOidc::count(&fx.oidc.refreshes), 0);
    assert!(fx.channel.kinds().is_empty());
}

#[tokio::test]
async fn an_unwritable_board_sends_no_notice() {
    let fx = Fixture::new(SelfStart::Notify);
    std::fs::create_dir_all(fx.board_dir.parent().expect("parent")).expect("mkdir");
    std::fs::write(&fx.board_dir, b"not a directory").expect("block the board dir");

    let result = fx.keeper().ensure_fresh().await;

    assert!(result.is_err(), "{result:?}");
    assert!(fx.channel.kinds().is_empty());
}

#[tokio::test]
async fn an_undelivered_notice_is_sent_again_on_the_next_ask() {
    let fx = Fixture::new(SelfStart::Notify);
    let refusing = Arc::new(Recording {
        refuse: true,
        ..Recording::default()
    });
    let keeper = fx.keeper_with(refusing);

    let first = keeper.ensure_fresh().await;
    assert!(needed(&first), "{first:?}");
    assert_eq!(fx.board().notified_lapse, 0, "the claim was taken back");

    let second = fx.keeper().ensure_fresh().await;
    assert!(needed(&second), "{second:?}");
    assert_eq!(fx.channel.kinds(), vec!["sign_in_needed"]);
    assert_eq!(fx.board().lapse, 1, "still the same lapse");
}

#[test]
fn each_mode_decides_once_per_lapse() {
    let pid = std::process::id();
    for (mode, first) in [
        (SelfStart::Off, LapseAction::Nothing),
        (SelfStart::Notify, LapseAction::Notify(1)),
        (SelfStart::StartDeviceCode, LapseAction::StartFlow(1)),
    ] {
        let mut board = Board::default();
        board.record_lapse("test");
        assert_eq!(decide(&mut board, mode, t0(), pid), first, "{mode:?}");
        assert_eq!(
            decide(&mut board, mode, t0(), pid),
            LapseAction::Nothing,
            "{mode:?}"
        );
    }
    // A declined flow is not started again in the same lapse.
    let mut board = Board {
        lapse: 1,
        lapsed: true,
        declined_lapse: 1,
        notified_lapse: 1,
        ..Board::default()
    };
    assert_eq!(
        decide(&mut board, SelfStart::StartDeviceCode, t0(), pid),
        LapseAction::Nothing
    );
}

#[tokio::test]
async fn a_refused_device_code_leaves_the_sign_in_needed() {
    let fx = Fixture::new(SelfStart::StartDeviceCode);
    fx.oidc.script_polls(vec![
        Err(OidcError::AuthorizationPending),
        Err(OidcError::AccessDenied),
    ]);
    let (izzie, cto) = (fx.keeper(), fx.keeper());

    let (a, b) = tokio::join!(izzie.ensure_fresh(), cto.ensure_fresh());
    assert!(needed(&a) && needed(&b), "{a:?} {b:?}");
    assert_eq!(flow_of(&[&izzie, &cto]).await, FlowOutcome::Refused);

    assert_eq!(FakeOidc::count(&fx.oidc.starts), 1, "one shared flow");
    assert_eq!(fx.channel.kinds(), vec!["device_code", "flow_ended"]);
    let sent = fx.channel.sent.lock().expect("lock").clone();
    let Notice::DeviceCode { user_code, .. } = &sent[0] else {
        panic!("{sent:?}");
    };
    assert_eq!(user_code, "ABCD-EFGH");
    assert!(!sent[0].text().contains("device-code-not-shown"));
    let board = fx.board();
    assert!(board.lapsed && board.flow.is_none());
    assert_eq!(
        (board.declined_lapse, board.last_outcome),
        (1, Some(FlowOutcome::Refused))
    );
    assert!(fx.cached().is_none(), "no token after a refusal");

    let again = izzie.ensure_fresh().await;
    assert!(needed(&again), "{again:?}");
    assert_eq!(
        FakeOidc::count(&fx.oidc.starts),
        1,
        "no second prompt in this lapse"
    );
    assert_eq!(fx.channel.kinds().len(), 2);
}

#[tokio::test]
async fn an_expired_device_code_is_declined_once() {
    let oidc = FakeOidc::plain();
    *oidc.start_answer.lock().expect("lock") = Ok(device_start(30));
    let fx = Fixture::with_oidc(SelfStart::StartDeviceCode, oidc);
    let keeper = fx.keeper();

    assert!(needed(&keeper.ensure_fresh().await));
    assert_eq!(flow_of(&[&keeper]).await, FlowOutcome::Expired);

    assert!(FakeOidc::count(&fx.oidc.polls) <= 6);
    let board = fx.board();
    assert_eq!(
        (board.declined_lapse, board.last_outcome),
        (1, Some(FlowOutcome::Expired))
    );
    assert!(board.lapsed);
}

#[tokio::test]
async fn an_approved_sign_in_recovers_and_calls_pass() {
    let fx = Fixture::new(SelfStart::StartDeviceCode);
    fx.oidc.script_polls(vec![
        Err(OidcError::AuthorizationPending),
        Err(OidcError::SlowDown),
        Ok(grant("new-access", Some("new-refresh"))),
    ]);
    // Expired and not refreshable, with a live client registration.
    fx.seed(&token(t0() - Duration::minutes(1), false));
    let keeper = fx.keeper();

    assert!(needed(&keeper.ensure_fresh().await));
    assert_eq!(flow_of(&[&keeper]).await, FlowOutcome::SignedIn);

    let cached = fx.cached().expect("the new token");
    assert_eq!(cached.access_token, "new-access");
    assert!(cached.refreshable(fx.clock.now()));
    assert_eq!(mode_of(&fx.cache_file), 0o600);
    assert_eq!(fx.channel.kinds(), vec!["device_code", "signed_in"]);
    assert!(!fx.board().lapsed);
    assert!(matches!(
        keeper.ensure_fresh().await,
        Ok(Freshness::Fresh { .. })
    ));
    assert_eq!(
        FakeOidc::count(&fx.oidc.registers),
        0,
        "the cached registration was reused"
    );
}

#[tokio::test]
async fn a_failed_cache_write_does_not_sign_in() {
    if unsafe { libc::geteuid() } == 0 {
        return; // root ignores the mode this test relies on
    }
    let fx = Fixture::new(SelfStart::StartDeviceCode);
    fx.oidc.script_polls(vec![Ok(grant("new-access", None))]);
    let dir = fx.cache_file.parent().expect("cache dir").to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let keeper = fx.keeper();

    assert!(needed(&keeper.ensure_fresh().await));
    let outcome = keeper.take_flow().expect("a flow").await.expect("task");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");

    assert!(
        matches!(outcome, Err(SignInError::Io { .. })),
        "{outcome:?}"
    );
    let board = fx.board();
    assert!(board.lapsed, "still sign-in needed");
    assert_eq!(
        (board.declined_lapse, board.last_outcome),
        (0, Some(FlowOutcome::Failed))
    );
    assert!(fx.cached().is_none());
}

#[tokio::test]
async fn a_flow_whose_start_fails_can_be_claimed_again() {
    let oidc = FakeOidc::plain();
    *oidc.start_answer.lock().expect("lock") = Err(OidcError::Transport("down".into()));
    let fx = Fixture::with_oidc(SelfStart::StartDeviceCode, oidc);
    let keeper = fx.keeper();

    assert!(needed(&keeper.ensure_fresh().await));
    let outcome = keeper.take_flow().expect("a flow").await.expect("task");
    assert!(matches!(outcome, Err(SignInError::Oidc(_))), "{outcome:?}");
    assert!(
        fx.channel.kinds().is_empty(),
        "no code was shown, so no end notice"
    );
    assert!(fx.board().flow.is_none());

    assert!(needed(&keeper.ensure_fresh().await));
    let _ = keeper.take_flow().expect("a second claim").await;
    assert_eq!(FakeOidc::count(&fx.oidc.starts), 2);
}

#[tokio::test]
async fn an_undelivered_device_code_fails_the_flow() {
    let fx = Fixture::new(SelfStart::StartDeviceCode);
    let refusing = Arc::new(Recording {
        refuse: true,
        ..Recording::default()
    });
    let keeper = fx.keeper_with(refusing);

    assert!(needed(&keeper.ensure_fresh().await));
    let outcome = keeper.take_flow().expect("a flow").await.expect("task");

    assert!(
        matches!(outcome, Err(SignInError::Channel(_))),
        "{outcome:?}"
    );
    assert_eq!(
        FakeOidc::count(&fx.oidc.polls),
        0,
        "no poll without a shown code"
    );
    let board = fx.board();
    assert!(board.flow.is_none() && board.lapsed);
    assert_eq!(board.last_outcome, Some(FlowOutcome::Failed));
}

#[tokio::test]
async fn the_owner_start_shows_the_pending_code() {
    let fx = Fixture::new(SelfStart::Notify);
    let pending = PendingFlow {
        pid: std::process::id(),
        lapse: 1,
        user_code: Some("WXYZ-1234".into()),
        verification_uri: Some("https://portal.example.invalid/device".into()),
        expires_at: t0() + Duration::minutes(5),
    };
    BoardStore::in_dir(&fx.board_dir)
        .update(|b| {
            b.record_lapse("test");
            b.flow = Some(pending.clone());
        })
        .expect("seed the board");

    let start = fx.keeper().start_by_owner().await.expect("start");

    assert_eq!(start, OwnerStart::Pending(pending));
    assert_eq!(FakeOidc::count(&fx.oidc.starts), 0, "never a second flow");
}

#[tokio::test]
async fn the_expires_soon_notice_goes_once_a_day_before_the_end() {
    let fx = Fixture::new(SelfStart::StartDeviceCode);
    fx.seed(&token(t0() + Duration::days(30), true));
    let keeper = fx.keeper();

    keeper.ensure_fresh().await.expect("fresh");
    assert!(
        fx.channel.kinds().is_empty(),
        "the session has just started"
    );

    fx.clock.advance(Duration::days(6).num_seconds() + 3600);
    keeper.ensure_fresh().await.expect("fresh");
    keeper.ensure_fresh().await.expect("fresh");

    assert_eq!(fx.channel.kinds(), vec!["expires_soon"]);
}

/// #14805: the flow counts as a flight from the lapse that starts it until
/// it saves the token, so the daemon's idle exit cannot end it.
#[tokio::test]
async fn a_started_flow_is_a_flight_until_it_ends() {
    let fx = Fixture::new(SelfStart::StartDeviceCode);
    fx.oidc.script_polls(vec![
        Err(OidcError::AuthorizationPending),
        Ok(grant("new-access", Some("new-refresh"))),
    ]);
    let keeper = fx.keeper();

    assert!(needed(&keeper.ensure_fresh().await));
    assert_eq!(
        keeper.flights.running(),
        1,
        "the flight starts with the spawn"
    );
    let outcome = keeper.take_flow().expect("a flow").await.expect("task");

    assert!(matches!(outcome, Ok(FlowOutcome::SignedIn)), "{outcome:?}");
    assert_eq!(keeper.flights.running(), 0, "the flight ends with the flow");
    assert_eq!(fx.cached().expect("saved").access_token, "new-access");
}

/// #14805: a server `expires_in` out of range fails the flow or the refresh
/// with an error; nothing panics and no token is written.
#[tokio::test]
async fn an_out_of_range_expires_in_is_refused_without_a_panic() {
    let oidc = FakeOidc::plain();
    *oidc.start_answer.lock().expect("lock") = Ok(device_start(i64::MAX));
    let fx = Fixture::with_oidc(SelfStart::StartDeviceCode, oidc);
    let keeper = fx.keeper();
    assert!(needed(&keeper.ensure_fresh().await));
    let outcome = keeper.take_flow().expect("a flow").await.expect("no panic");
    assert!(
        matches!(outcome, Err(SignInError::Oidc(OidcError::Malformed))),
        "{outcome:?}"
    );

    let fx = Fixture::new(SelfStart::StartDeviceCode);
    let mut huge = grant("new-access", None);
    huge.expires_in = i64::MAX;
    fx.oidc.script_polls(vec![Ok(huge.clone())]);
    let keeper = fx.keeper();
    assert!(needed(&keeper.ensure_fresh().await));
    let outcome = keeper.take_flow().expect("a flow").await.expect("no panic");
    assert!(
        matches!(outcome, Err(SignInError::Oidc(OidcError::Malformed))),
        "{outcome:?}"
    );
    assert!(fx.cached().is_none(), "no token is written");
    assert!(fx.board().lapsed);

    let fx = Fixture::new(SelfStart::Notify);
    let seeded = token(t0() + Duration::minutes(8), true);
    fx.seed(&seeded);
    *fx.oidc.refresh_answer.lock().expect("lock") = Ok(huge);
    let refreshed = fx.keeper().ensure_fresh().await;
    assert!(
        matches!(refreshed, Err(SignInError::Oidc(OidcError::Malformed))),
        "{refreshed:?}"
    );
    assert_eq!(fx.cached(), Some(seeded), "the old token stays");
}

/// #15016: a huge server `interval` is clamped to the bound, a slow-down
/// cannot pass it, and the last sleep ends at the code's expiry, not after.
#[tokio::test]
async fn a_huge_poll_interval_is_clamped_and_ends_at_the_code_expiry() {
    use crate::aws_signin::flow::MAX_POLL_INTERVAL_SECS;

    for interval in [i64::MAX, 1_000_000_000] {
        let oidc = FakeOidc::plain();
        let mut start = device_start(90);
        start.interval = interval;
        *oidc.start_answer.lock().expect("lock") = Ok(start);
        oidc.script_polls(vec![Err(OidcError::SlowDown)]);
        let fx = Fixture::with_oidc(SelfStart::StartDeviceCode, oidc);
        let keeper = fx.keeper();

        assert!(needed(&keeper.ensure_fresh().await));
        let outcome = keeper.take_flow().expect("a flow").await.expect("no panic");

        assert!(matches!(outcome, Ok(FlowOutcome::Expired)), "{outcome:?}");
        // One poll after a 60 s sleep, then a 30 s sleep to the expiry.
        assert_eq!(MAX_POLL_INTERVAL_SECS, 60);
        assert_eq!(FakeOidc::count(&fx.oidc.polls), 1, "interval {interval}");
        assert_eq!(
            fx.clock.now(),
            t0() + Duration::seconds(90),
            "interval {interval}"
        );
    }
}
