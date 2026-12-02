use super::*;
use crate::config::{AppConfig, TerminalChoice};
use crate::domain::RunState;
use crate::runs::rig::ready;

#[tokio::test]
async fn settings_are_clamped_saved_and_read_back_by_a_new_start() {
    let rig = ready().await;
    assert_eq!(rig.svc.settings(), AgentSettings::default());
    let saved = rig.svc.set_settings(AgentSettings { max_runs: 40, terminal: TerminalChoice::ITerm, ..AgentSettings::default() }).unwrap();
    assert_eq!(saved.max_runs, 6);
    assert_eq!(rig.svc.settings(), saved);
    assert_eq!(AppConfig::load(&rig.fx.core.data_dir()).agents, saved);
}

#[tokio::test]
async fn the_concurrency_limit_comes_from_the_settings() {
    let served = crate::runs::link::served::Served::new(crate::runs::rig::WORKS_UNTIL_STOPPED, 4);
    let fx = crate::inbox::testing::fixture_watching(&["acme/webshop"]).await;
    let harness = crate::runs::rig::mock_harness(&fx.core, &served);
    let rig = crate::runs::rig::ready_on(fx, |svc| svc.with_harness(harness)).await;
    rig.svc.set_settings(AgentSettings { max_runs: 1, ..AgentSettings::default() }).unwrap();
    let first = rig.launched(1).await;
    rig.until(&first, "worked", |r| r.state == RunState::Working).await;
    let queued = rig.fx.core.queue_test_run(rig.spec(2), Some(rig.fx.item("CA-1"))).await.unwrap();
    let waiting = rig.svc.start_now(&queued.id).await.unwrap();
    assert_eq!((waiting.state, waiting.slot_wait_since.is_some()), (RunState::Queued, true), "over the cap it waits for a slot");
    assert_eq!(crate::runs::rig::sessions_on(&served).await, 1);
}
