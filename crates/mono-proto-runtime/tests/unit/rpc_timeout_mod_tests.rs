use super::*;

#[test]
fn extend_streaming_deadlines_moves_forward() {
    let now = std::time::Instant::now();
    let mut attempt = now;
    let mut overall = now;
    let mut hard = now;
    extend_streaming_deadlines(&mut attempt, &mut overall, &mut hard);
    assert!(overall > now);
    assert!(hard > overall);
    assert!(attempt > now);
}

#[test]
fn reuse_budget_timeout_parks_clean_transport_instead_of_disconnecting() {
    use crate::MtprotoError;
    use crate::rpc::may_park_reused_transport_on_error;

    let budget_err = MtprotoError::Message("RPC timeout: optional read budget".into());
    let io_timeout = MtprotoError::Message("RPC timeout recv=0 needed=4 available=0".into());
    let broken_pipe = MtprotoError::Message("connection reset by peer".into());

    assert!(may_park_reused_transport_on_error(true, true, false, &budget_err));
    assert!(may_park_reused_transport_on_error(true, true, false, &io_timeout));
    assert!(!may_park_reused_transport_on_error(true, true, true, &io_timeout));
    assert!(!may_park_reused_transport_on_error(false, true, false, &budget_err));
    assert!(!may_park_reused_transport_on_error(true, false, false, &io_timeout));
    assert!(!may_park_reused_transport_on_error(true, true, false, &broken_pipe));
}
