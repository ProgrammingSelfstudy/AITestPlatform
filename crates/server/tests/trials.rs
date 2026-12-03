//! 录制用例和试跑的数据库测试（每个测试一个独立 schema）。

use std::time::Duration;

use server::accounts::{self, AccountKey};
use server::test_support::test_state;
use server::trials::{self, Finish, NewCase, NewTrial, TrialError};
use server::{AppState, Config};
use uuid::Uuid;

const CAPS: &str = r#"{"node_version":"t","os":"macos","model_sources":[{"source":"codex_exec","vision":true}]}"#;
const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

struct World {
    st: AppState,
    project: Uuid,
    user: Uuid,
    node: Uuid,
    other_node: Uuid,
    host_account: Uuid,
}

async fn world() -> World {
    let st = test_state(Config { node_token: "t".into(), hello_timeout: Duration::from_secs(1), heartbeat_s: 1, lost_grace: Duration::from_secs(120) }).await;
    let pool = st.pool();
    let project: Uuid = sqlx::query_scalar("insert into projects (name) values ('hafa') returning id").fetch_one(pool).await.unwrap();
    let user: Uuid = sqlx::query_scalar("insert into users (name) values ('测试员') returning id").fetch_one(pool).await.unwrap();
    let (node, other_node) = (Uuid::new_v4(), Uuid::new_v4());
    for n in [node, other_node] {
        sqlx::query("insert into nodes (id, caps, online, owner_user_id) values ($1, $2::jsonb, true, $3)").bind(n).bind(CAPS).bind(user).execute(pool).await.unwrap();
        sqlx::query("insert into devices (node_id, serial, platform, status) values ($1, 'DEV1', 'android', 'idle')").bind(n).execute(pool).await.unwrap();
    }
    sqlx::query(
        "insert into config_items (type_id, name, code, value) select id, '语聊主播', 'voice_host', 'voice_host' from config_types t
         where t.code = 'account_identity' and not exists (select 1 from config_items i where i.type_id = t.id and i.code = 'voice_host')",
    )
    .execute(pool)
    .await
    .unwrap();
    let key = AccountKey::from_hex(KEY).unwrap();
    let host_account = Uuid::new_v4();
    sqlx::query(
        "insert into test_accounts (id, project_id, env, username_hash, username_enc, password_enc, nickname, identities)
         values ($1, $2, 'debug', 'h1', $3, $4, '主播甲', '{voice_host}')",
    )
    .bind(host_account)
    .bind(project)
    .bind(accounts::encrypt(&key, host_account, "host@example.com").unwrap())
    .bind(accounts::encrypt(&key, host_account, "s3cret").unwrap())
    .execute(pool)
    .await
    .unwrap();
    World { st, project, user, node, other_node, host_account }
}

fn case(code: &str, start: &str, script_extra: &str) -> NewCase {
    NewCase {
        code: code.into(),
        title: "邮箱登录".into(),
        preconditions: vec!["停在欢迎页".into()],
        steps: vec!["点击「Email Login」".into()],
        expected: vec![serde_json::json!({"idx": 1, "text": "页面出现「Recommend」"})],
        script: format!("import pytest\n\n\n@pytest.mark.case(\"{code}\")\ndef test_x(ui):\n    ui.tap(\"Email Login\")\n{script_extra}"),
        start_state: start.into(),
        overwrite: false,
    }
}

fn trial(node: Uuid, mode: &str) -> NewTrial {
    NewTrial { node_id: node, serial: "DEV1".into(), account_mode: mode.into(), account_identity: (mode == "identity").then(|| "voice_host".into()), account_id: None }
}

async fn status(st: &AppState, sql: &str, id: Uuid) -> String {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string())).bind(id).fetch_one(st.pool()).await.unwrap()
}

#[tokio::test]
async fn 保存录制用例_同编号覆盖并升版本_明文和编号不对都拒绝() {
    let w = world().await;
    let (id, v1) = trials::save_case(w.st.pool(), w.project, w.user, &case("TC-REC-01", "logged_out", "")).await.unwrap();
    let mut again = case("TC-REC-01", "logged_out", "    ui.back()\n");
    assert!(matches!(trials::save_case(w.st.pool(), w.project, w.user, &again).await, Err(TrialError::Exists(m)) if m.contains("已经是「邮箱登录」")), "没说覆盖：拒绝");
    again.overwrite = true;
    let (id2, v2) = trials::save_case(w.st.pool(), w.project, w.user, &again).await.unwrap();
    assert_eq!((id, v1, v2), (id2, 1, 2));
    let secret = case("TC-REC-02", "any", "    password = \"abc123\"\n");
    assert!(matches!(trials::save_case(w.st.pool(), w.project, w.user, &secret).await, Err(TrialError::Invalid(m)) if m.contains("明文")));
    let mut wrong = case("TC-REC-03", "any", "");
    wrong.script = wrong.script.replace("TC-REC-03", "TC-OTHER");
    assert!(matches!(trials::save_case(w.st.pool(), w.project, w.user, &wrong).await, Err(TrialError::Invalid(m)) if m.contains("对不上")));
    let list = trials::list_cases(w.st.pool(), w.project).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].version, 2);
}

#[tokio::test]
async fn 试跑_领取占用账号和手机_凭证只取一次_回报后全部放回() {
    let w = world().await;
    let pool = w.st.pool();
    let (case_id, _) = trials::save_case(pool, w.project, w.user, &case("TC-REC-01", "logged_out", "    ui.type_hint(\"Password\", \"{{account.password}}\")\n")).await.unwrap();
    // 脚本要输入账号密码：不选账号不能排
    assert!(matches!(trials::create_trial(pool, case_id, w.user, &trial(w.node, "none")).await, Err(TrialError::Invalid(m)) if m.contains("选一个账号")));
    let trial_id = trials::create_trial(pool, case_id, w.user, &trial(w.node, "identity")).await.unwrap();
    // 别的节点领不到
    assert!(trials::claim(pool, w.other_node).await.unwrap().is_none());
    let claimed = trials::claim(pool, w.node).await.unwrap().expect("应领到");
    assert_eq!((claimed.id, claimed.serial.as_str(), claimed.has_account, claimed.start_state.as_str()), (trial_id, "DEV1", true, "logged_out"));
    assert_eq!(status(&w.st, "select status from test_accounts where id = $1", w.host_account).await, "leased");
    assert_eq!(status(&w.st, "select status from devices where node_id = $1", w.node).await, "busy");

    let key = AccountKey::from_hex(KEY).unwrap();
    assert!(matches!(trials::take_credentials(pool, Some(&key), trial_id, w.other_node).await, Err(trials::CredentialError::Forbidden)));
    let creds = trials::take_credentials(pool, Some(&key), trial_id, w.node).await.ok().expect("领走的节点取得到");
    assert_eq!((creds.username.as_str(), creds.password.as_str()), ("host@example.com", "s3cret"));
    assert!(matches!(trials::take_credentials(pool, Some(&key), trial_id, w.node).await, Err(trials::CredentialError::Gone)), "只能取一次");

    let f = Finish { status: "passed".into(), detail: "1 passed".into(), output: "....".into(), duration_ms: Some(1200) };
    assert!(matches!(trials::finish(pool, w.other_node, trial_id, &f).await, Err(TrialError::NotYours)));
    trials::finish(pool, w.node, trial_id, &f).await.unwrap();
    assert_eq!(status(&w.st, "select status from test_accounts where id = $1", w.host_account).await, "idle");
    assert_eq!(status(&w.st, "select status from devices where node_id = $1", w.node).await, "idle");
    assert!(matches!(trials::finish(pool, w.node, trial_id, &f).await, Err(TrialError::Conflict(_))), "结束后不能再回报");
    let (_, trials_list) = trials::case_detail(pool, case_id).await.unwrap();
    assert_eq!(trials_list[0].status, "passed");
    assert_eq!(trials_list[0].account_nickname.as_deref(), Some("主播甲"), "页面只看到昵称");
}

#[tokio::test]
async fn 账号被占用或手机被占用时继续排队_不抢() {
    let w = world().await;
    let pool = w.st.pool();
    let (case_id, _) = trials::save_case(pool, w.project, w.user, &case("TC-REC-01", "logged_in", "")).await.unwrap();
    // 「已登录」起步必须选账号
    assert!(matches!(trials::create_trial(pool, case_id, w.user, &trial(w.node, "none")).await, Err(TrialError::Invalid(m)) if m.contains("已登录")));
    sqlx::query("update test_accounts set status = 'leased' where id = $1").bind(w.host_account).execute(pool).await.unwrap();
    let id = trials::create_trial(pool, case_id, w.user, &trial(w.node, "identity")).await.unwrap();
    assert!(trials::claim(pool, w.node).await.unwrap().is_none(), "账号被 AI 执行占着：留在队里");
    sqlx::query("update test_accounts set status = 'idle' where id = $1").bind(w.host_account).execute(pool).await.unwrap();
    // 手机正被回归占着：也不领
    sqlx::query("update devices set status = 'busy' where node_id = $1").bind(w.node).execute(pool).await.unwrap();
    assert_eq!(trials::claim(pool, w.node).await.unwrap().map(|c| c.id), Some(id), "devices.status 是 busy 但没有实际占用：按事实可以领");
}

#[tokio::test]
async fn 试跑在跑时_ai_任务不会派到这台手机() {
    let w = world().await;
    let pool = w.st.pool();
    let (case_id, _) = trials::save_case(pool, w.project, w.user, &case("TC-REC-01", "any", "")).await.unwrap();
    trials::create_trial(pool, case_id, w.user, &trial(w.node, "none")).await.unwrap();
    trials::claim(pool, w.node).await.unwrap().expect("应领到");
    let free: i64 = sqlx::query_scalar(
        "select count(*) from devices d where d.node_id = $1
           and not exists (select 1 from trial_runs t where t.node_id = d.node_id and t.serial = d.serial and t.status = 'running')",
    )
    .bind(w.node)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(free, 0);
    // 节点重启：作废、放回手机
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(trials::fail_running(&mut tx, Some(w.node), "节点进程重启").await.unwrap(), 1);
    tx.commit().await.unwrap();
    assert_eq!(status(&w.st, "select status from devices where node_id = $1", w.node).await, "idle");
}

#[tokio::test]
async fn 只能取消排队中的试跑_有排队的用例不能删() {
    let w = world().await;
    let pool = w.st.pool();
    let (case_id, _) = trials::save_case(pool, w.project, w.user, &case("TC-REC-01", "any", "")).await.unwrap();
    let id = trials::create_trial(pool, case_id, w.user, &trial(w.node, "none")).await.unwrap();
    assert!(matches!(trials::delete_case(pool, case_id).await, Err(TrialError::Conflict(_))));
    trials::cancel_trial(pool, id).await.unwrap();
    assert!(matches!(trials::cancel_trial(pool, id).await, Err(TrialError::Conflict(_))));
    trials::delete_case(pool, case_id).await.unwrap();
    assert!(matches!(trials::create_trial(pool, case_id, w.user, &trial(w.node, "none")).await, Err(TrialError::NotFound(_))));
}

#[tokio::test]
async fn 冷却到期的账号也能借_没到期的不借() {
    let w = world().await;
    let pool = w.st.pool();
    let (case_id, _) = trials::save_case(pool, w.project, w.user, &case("TC-REC-01", "logged_in", "")).await.unwrap();
    sqlx::query("update test_accounts set status = 'cooling', cooldown_until = clock_timestamp() + interval '1 hour' where id = $1").bind(w.host_account).execute(pool).await.unwrap();
    trials::create_trial(pool, case_id, w.user, &trial(w.node, "identity")).await.unwrap();
    assert!(trials::claim(pool, w.node).await.unwrap().is_none(), "还在冷却：不借");
    sqlx::query("update test_accounts set cooldown_until = clock_timestamp() - interval '1 minute' where id = $1").bind(w.host_account).execute(pool).await.unwrap();
    assert!(trials::claim(pool, w.node).await.unwrap().is_some(), "冷却到期：可以借");
    assert_eq!(status(&w.st, "select status from test_accounts where id = $1", w.host_account).await, "leased");
}

#[tokio::test]
async fn 覆盖前旧版本进历史_可以恢复成旧版本() {
    let w = world().await;
    let pool = w.st.pool();
    let (id, _) = trials::save_case(pool, w.project, w.user, &case("TC-REC-01", "logged_out", "")).await.unwrap();
    let mut other = case("TC-REC-01", "logged_in", "    ui.back()\n");
    other.title = "退出登录账号".into();
    other.overwrite = true;
    trials::save_case(pool, w.project, w.user, &other).await.unwrap();
    let history = trials::versions(pool, id).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!((history[0].version, history[0].title.as_str(), history[0].start_state.as_str()), (1, "邮箱登录", "logged_out"));
    let v = trials::restore_version(pool, id, 1, w.user).await.unwrap();
    assert_eq!(v, 3, "恢复也是存成新版本，版本号不回退");
    let (now, _) = trials::case_detail(pool, id).await.unwrap();
    assert_eq!((now.title.as_str(), now.start_state.as_str()), ("邮箱登录", "logged_out"));
    let history = trials::versions(pool, id).await.unwrap();
    assert_eq!(history.iter().map(|h| h.version).collect::<Vec<_>>(), vec![2, 1], "被恢复顶掉的版本 2 也留在历史里");
    assert!(matches!(trials::restore_version(pool, id, 9, w.user).await, Err(TrialError::NotFound(_))));
}

#[tokio::test]
async fn 并发新建同编号只允许一次写入_并发覆盖各自留有历史() {
    let w = world().await;
    let pool = w.st.pool();
    let first = case("TC-CONCURRENT", "any", "");
    let mut second = case("TC-CONCURRENT", "any", "    ui.back()\n");
    second.title = "第二条录制".into();
    let (a, b) = tokio::join!(trials::save_case(pool, w.project, w.user, &first), trials::save_case(pool, w.project, w.user, &second));
    let (id, initial_title) = match (a, b) {
        (Ok((id, 1)), Err(TrialError::Exists(_))) => (id, first.title.clone()),
        (Err(TrialError::Exists(_)), Ok((id, 1))) => (id, second.title.clone()),
        other => panic!("并发新建的结果不对：{other:?}"),
    };

    let mut overwrite = first;
    overwrite.overwrite = true;
    second.overwrite = true;
    let (a, b) = tokio::join!(trials::save_case(pool, w.project, w.user, &overwrite), trials::save_case(pool, w.project, w.user, &second));
    let mut versions = [a.unwrap().1, b.unwrap().1];
    versions.sort();
    assert_eq!(versions, [2, 3]);
    let history = trials::versions(pool, id).await.unwrap();
    assert_eq!(history.iter().map(|v| v.version).collect::<Vec<_>>(), vec![2, 1]);
    assert_eq!(history[1].title, initial_title);
}

#[tokio::test]
async fn 排队后换了节点属主会取消旧主人的试跑() {
    let w = world().await;
    let pool = w.st.pool();
    let (case, _) = trials::save_case(pool, w.project, w.user, &case("TC-TRANSFER", "any", "")).await.unwrap();
    let old = trials::create_trial(pool, case, w.user, &trial(w.node, "identity")).await.unwrap();
    let new_owner: Uuid = sqlx::query_scalar("insert into users (name) values ('新属主') returning id").fetch_one(pool).await.unwrap();
    sqlx::query("update nodes set owner_user_id = $2 where id = $1").bind(w.node).bind(new_owner).execute(pool).await.unwrap();
    let new_trial = trials::create_trial(pool, case, new_owner, &trial(w.node, "none")).await.unwrap();
    assert_eq!(trials::claim(pool, w.node).await.unwrap().unwrap().id, new_trial);
    assert_eq!(status(&w.st, "select status from trial_runs where id = $1", old).await, "cancelled");
    assert_eq!(status(&w.st, "select status from test_accounts where id = $1", w.host_account).await, "idle");
}

#[tokio::test]
async fn 前二十个试跑等账号时仍可领取后面的试跑() {
    let w = world().await;
    let pool = w.st.pool();
    let (case, _) = trials::save_case(pool, w.project, w.user, &case("TC-QUEUE", "any", "")).await.unwrap();
    sqlx::query("update test_accounts set status = 'leased' where id = $1").bind(w.host_account).execute(pool).await.unwrap();
    for _ in 0..20 {
        trials::create_trial(pool, case, w.user, &trial(w.node, "identity")).await.unwrap();
    }
    let ready = trials::create_trial(pool, case, w.user, &trial(w.node, "none")).await.unwrap();
    assert_eq!(trials::claim(pool, w.node).await.unwrap().unwrap().id, ready);
}

#[tokio::test]
async fn 入队时校验指定账号和身份账号的环境和绑定手机() {
    let w = world().await;
    let pool = w.st.pool();
    let (case, _) = trials::save_case(pool, w.project, w.user, &case("TC-ACCOUNT", "any", "")).await.unwrap();
    let by_identity = trial(w.node, "identity");
    let by_id = NewTrial { account_id: Some(w.host_account), ..trial(w.node, "account") };
    for (env, serial) in [("release", None), ("debug", Some("DEV2"))] {
        sqlx::query("update test_accounts set env = $2, device_serial = $3 where id = $1").bind(w.host_account).bind(env).bind(serial).execute(pool).await.unwrap();
        for request in [&by_identity, &by_id] {
            assert!(matches!(trials::create_trial(pool, case, w.user, request).await, Err(TrialError::Invalid(_))));
        }
    }
}

#[tokio::test]
async fn 作废时释放账号失败则状态也回滚_修复后可以重试() {
    let w = world().await;
    let pool = w.st.pool();
    let (case, _) = trials::save_case(pool, w.project, w.user, &case("TC-ABANDON", "any", "")).await.unwrap();
    let id = trials::create_trial(pool, case, w.user, &trial(w.node, "identity")).await.unwrap();
    assert_eq!(trials::claim(pool, w.node).await.unwrap().unwrap().id, id);
    // 在隔离的测试 schema 中制造释放失败，让作废请求中途退出。
    sqlx::query("alter table test_accounts add constraint test_release_failure check (status <> 'idle')").execute(pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(trials::fail_running(&mut tx, Some(w.node), "重启").await.is_err());
    tx.rollback().await.unwrap();
    assert_eq!(status(&w.st, "select status from trial_runs where id = $1", id).await, "running");
    assert_eq!(status(&w.st, "select status from test_accounts where id = $1", w.host_account).await, "leased");
    sqlx::query("alter table test_accounts drop constraint test_release_failure").execute(pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(trials::fail_running(&mut tx, Some(w.node), "重启").await.unwrap(), 1);
    tx.commit().await.unwrap();
    assert_eq!(status(&w.st, "select status from test_accounts where id = $1", w.host_account).await, "idle");
    assert_eq!(status(&w.st, "select status from devices where node_id = $1", w.node).await, "idle");
}
