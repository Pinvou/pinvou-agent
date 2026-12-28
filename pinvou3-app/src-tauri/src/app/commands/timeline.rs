// ───────────────────────────────────────────────────────────────────────────
// Session timing 诊断读取接口(2026-07 新增)
//
// timing_events.jsonl 此前已有耗时数据,但没有读取接口；token usage 则只发给前端
// 内存态进度条、不落盘。这两个命令把 sidecar 接通为内部诊断基础
// (模型耗时/失败轮次/上下文消耗),不是顶级历史产品入口。
// ───────────────────────────────────────────────────────────────────────────

/// 读取 session 的全部 timeline 事件(user_start / assistant_done 对 + usage),
/// 按 timestamp 升序。空 session / 无 timing 文件返回空数组(诊断面板按空态渲染)。
///
/// turn 在飞时给它的 user_start 打 live 标记并带出锚点(`message_index`:该轮
/// 用户消息在会话记录里的下标):web 端整页重载 / 未亲见 turn 开始的客户端
/// busy=false,若无标记前端会把在飞轮次误渲染成「已中断」(2026-11-23 升级
/// turn 实证);若没有锚点,前端只能按记录条数做位置配对,时间线里一旦有
/// 冗余记录(编辑重发、重试、回退都不清理 sidecar)live 记录就会被当冗余
/// 丢掉。孤儿轮次(turn 已死)不打标记,保持已中断。
///
/// 读面登记(ADR-0024):本命令只做字符集校验、**不做 id 类别拒绝**——辅助会话
/// (`aux-<parent_id>`)的读取确实发生(辅助面板的水合/发送按 id 重读,桌面
/// `chat:done` 亦做权威时间线重读;两条路径都不经排除 aux 的侧栏列表),但并非
/// 渲染承载性(水合路径前端 try/catch 退空、`chat:done` 重读失败保留本地投影,
/// 且辅助面板不投影 timelineEvents);规范要点是此读面不得长出 id 类别拒绝。
#[tauri::command]
pub async fn get_session_timeline(
    session_id: String,
    pool: tauri::State<'_, crate::features::assistant::engine_pool::EnginePool>,
) -> Result<Vec<crate::features::assistant::timing::TimelineEvent>, String> {
    // 防路径穿越:timing reader 内部走 sessions_root().join(session_id),
    // 必须先校验 session_id 字符集(只允许 [A-Za-z0-9_-]),否则可构造 ../ 越界。
    crate::features::sessions::validate_session_id(&session_id).map_err(|e| format!("{e:#}"))?;
    // Session's current reservation epoch (active reservation): a late-registering
    // cancelled turn (sending again after a normal cancel, where the old request
    // may register later than the new turn) must not shadow the still in-flight
    // active turn via the "last open turn" rule. A pool query failure is treated
    // as no preference, falling back to the existing "last open turn" rule. The
    // epoch must be resolved inside `spawn_blocking` immediately before the single
    // registry snapshot: resolving before spawn would let T1 close / T2 register
    // under G2 while `preferred` is still resolved against old epoch G1, yielding
    // `Unresolved` and failing to mark T2.
    //
    // 语义变化(round-4 m-22/F2 的接线修复):epoch 的解析结果以三态
    // (`PreferredLiveTurn`)传入可测主体,不再用 `and_then` 把「预约存在但
    // 注册表里没有对应登记」塌缩成 None —— 那会让读取面回落「最后一条
    // 开行」,正是指控 6 要击败的遮蔽规则。
    let pool = pool.inner().clone();
    // Take the registry snapshot after reading the file: `start_turn` registers
    // before writing the row, so if the snapshot were taken before reading, a
    // turn registered in between would read as an in-flight row without `live`
    // until the next refresh self-heals. Reading first then snapshotting avoids
    // missing that case; a turn that finishes during the file read simply lacks
    // `live` this once, and the frontend re-reads anyway when the terminal event
    // arrives. `in_flight` and `preferred` are fetched together under a single
    // lock in `live_turn_snapshot`, which does not block on the snapshot.
    tokio::task::spawn_blocking(move || {
        let preferred_epoch = pool.current_turn_generation(&session_id);
        session_timeline_events(&session_id, preferred_epoch)
    })
    .await
    .map_err(|error| format!("读取 session timeline 任务失败: {error}"))?
    .map_err(|error| format!("读取 session timeline 失败: {error}"))
}

/// Testable body of `get_session_timeline`: the command wrapper calls it after
/// resolving the active reservation epoch inside `spawn_blocking`, matching the
/// dependency-injection shape of `delete_chat_session_cascade` (Tauri `State`
/// cannot be constructed in unit tests; tests pass `None` to use the existing
/// "last open turn" rule).
fn session_timeline_events(
    session_id: &str,
    preferred_epoch: Option<u64>,
) -> std::io::Result<Vec<crate::features::assistant::timing::TimelineEvent>> {
    crate::features::assistant::timing::read_timeline(session_id).map(|mut events| {
        let (in_flight, preferred) =
            crate::features::assistant::timing::live_turn_snapshot(session_id, preferred_epoch);
        crate::features::assistant::timing::mark_live_open_turn(
            &mut events,
            &in_flight,
            &preferred,
        );
        events
    })
}

/// 聚合 session 级 stats:轮数 / token 累计 / cache 命中 / 成功失败数 / 首末时间。
/// 可供后续诊断入口消费。token 来自 timing_events 的 usage 字段(2026-07 起写入);
/// 老于此的 session 这些字段为 0。契约:sidecar 缺失时返回全零(与空 session
/// 不可区分),超过 32MiB 上限整体报错,单行损坏的行整行跳过(不计入;
/// 非法 UTF-8 字节无法按行读取,整体报错)。token 口径按写入者计——ACP
/// 收口与提交前 send_error 兜底轮恒为 0,引擎正常链路的失败轮可能携带
/// usage 并计入——逐条写入者证据见 `compute_stats` 文档,此处不重复。
#[tauri::command]
pub async fn get_session_stats(
    session_id: String,
) -> Result<crate::features::assistant::timing::SessionTimelineStats, String> {
    // 同 get_session_timeline:校验 session_id 字符集防路径穿越。
    crate::features::sessions::validate_session_id(&session_id).map_err(|e| format!("{e:#}"))?;
    tokio::task::spawn_blocking(move || {
        crate::features::assistant::timing::compute_stats(&session_id)
    })
    .await
    .map_err(|error| format!("统计 session timeline 任务失败: {error}"))?
    .map_err(|error| format!("统计 session timeline 失败: {error}"))
}

#[cfg(test)]
// The fixture holds the process-wide ENV_LOCK (std Mutex) across the await of
// the command under test to keep PINVOU3_HOME stable; cargo test runs test
// threads in parallel, and the lock is only contended by other env-writing
// tests, so it cannot deadlock.
#[allow(clippy::await_holding_lock)]
mod tests {
    use crate::features::assistant::timing::{
        TurnUsage, bind_turn_epoch, bind_turn_message_index, clear_session, finish_turn,
        finish_turn_with_usage, has_active_turn as timing_has_active_turn, start_turn,
    };

    /// 把 PINVOU3_HOME 指到一个空的临时目录并持有 ENV_LOCK(见 mod 级注释),
    /// 让每个用例的 timing sidecar 互不串扰。
    fn timing_home(
        tag: &str,
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        crate::platform::test_support::EnvRestore,
        std::path::PathBuf,
    ) {
        let (env_guard, env_restore) = crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timeline-cmd-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held via env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };
        (env_guard, env_restore, tmp)
    }

    /// ADR-0024 read-surface register, command-layer pin (round-2 m3): the
    /// registered surface is THIS command fn, not only the timing reader
    /// beneath it — a derived `aux-<parent>` id must pass the command's
    /// charset validation and read back without any id-class rejection. The
    /// store/timing leg is separately pinned in
    /// `features/assistant/timing.rs` tests.
    #[tokio::test]
    async fn get_session_timeline_reads_aux_ids() {
        let (_env_guard, _env_restore) =
            crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timeline-cmd-aux-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held via _env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "aux-l5cz0m8xq2k1b";
        start_turn(sid);
        finish_turn(sid, "Completed", None);

        // 2026-11-27 review 指控 6:命令注入 EnginePool(解析有效预约 epoch)
        // 后 Tauri `State` 无法在单测构造,读取行为经可测主体
        // `session_timeline_events` 驱动;命令层的字符集校验仍以源码形状钉住
        // ——校验语句必须先于 spawn_blocking,(aux-)id 的读面才不走拒绝。
        let command_source = include_str!("timeline.rs");
        let command_body = &command_source[command_source
            .find("pub async fn get_session_timeline(")
            .expect("get_session_timeline must exist")..];
        let spawn_at = command_body
            .find("tokio::task::spawn_blocking")
            .expect("command must read via spawn_blocking");
        assert!(
            command_body[..spawn_at].contains("validate_session_id"),
            "command must keep its charset validation before the blocking read"
        );

        let timeline =
            super::session_timeline_events(sid, None).expect("command-layer aux timeline read");
        assert_eq!(timeline.len(), 2, "aux timing events must stay readable");
        assert_eq!(timeline[0].event, "user_start");
        assert_eq!(timeline[1].event, "assistant_done");

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 命令层 pin:validate_session_id → spawn_blocking → 错误映射的整条链
    /// 在此真实执行(仅靠 protocol_tests 的源码形状 pin 不覆盖),非法
    /// 字符集的 id 必须在命令层被拒而不是落盘读取。
    #[tokio::test]
    async fn get_session_stats_aggregates_and_rejects_bad_ids() {
        let (_env_guard, _env_restore) =
            crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timeline-stats-cmd-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held via _env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-stats-cmd";
        start_turn(sid);
        finish_turn_with_usage(
            sid,
            "Completed",
            None,
            Some(TurnUsage {
                input_tokens: 7,
                ..Default::default()
            }),
        );

        let stats = super::get_session_stats(sid.to_string())
            .await
            .expect("command-layer stats read");
        assert_eq!(stats.turn_count, 1);
        assert_eq!(stats.completed_turns, 1);
        assert_eq!(stats.total_input_tokens, 7);

        assert!(
            super::get_session_stats("bad/id".to_string())
                .await
                .is_err(),
            "字符集外的 session_id 必须在命令层被拒"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// lib.rs 的 invoke_handler 注册在 repo 级无 pin(command_protocol! 只钉
    /// 源码形状,注册被删时所有测试仍绿,命令 404;同 global_shortcut 的
    /// 处理),此处钉本命令的注册条目。
    #[test]
    fn get_session_stats_stays_registered_in_invoke_handler() {
        let lib = include_str!("../../lib.rs");
        assert!(
            lib.contains("commands::timeline::get_session_stats,"),
            "get_session_stats 必须保留在 generate_handler 注册表"
        );
    }

    /// live 门控 + 锚点的命令层 pin(round-1 评审 P2-3):在飞轮次必须带
    /// live 标记和自己绑定的 message_index;补上终态后 live 标记消失。
    /// 2026-11-26 review(指控 1)修订锚点契约:绑定的下标随 assistant_done
    /// 持久化——已收口记录(含被编辑重发替换的旧尝试)重载后仍按锚点精确
    /// 配对,不再跌进尾部对齐把历史徽章整体错位;user_start 行的传输层锚点
    /// 依旧只在 live 行出现。
    /// 门控的反向(孤儿不标记)由下一个用例钉住——这里终态补上后本就没有
    /// 无终态记录可标,单靠这一条钉不住门控。
    #[tokio::test]
    async fn get_session_timeline_flags_only_in_flight_turn() {
        let (_env_guard, _env_restore, tmp) = timing_home("live");

        let sid = "session-live-cmd-gate";
        let turn_id = start_turn(sid);
        assert!(bind_turn_message_index(sid, &turn_id, 4));

        let in_flight = super::session_timeline_events(sid, None).expect("in-flight timeline read");
        assert_eq!(in_flight.len(), 1, "open turn has only the user_start row");
        assert!(in_flight[0].live, "the gate must flag the open turn");
        assert_eq!(
            in_flight[0].message_index,
            Some(4),
            "the flag must carry the in-flight turn's own anchor"
        );
        assert!(
            !in_flight[0].anchor_pending_replacement,
            "append-sends never set the pending-replacement flag"
        );
        assert!(timing_has_active_turn(sid), "precondition: turn in flight");

        // 终态落盘后 live 标记消失;持久化锚点随 assistant_done 留存。
        finish_turn(sid, "Interrupted", None);

        let closed = super::session_timeline_events(sid, None).expect("closed timeline read");
        assert_eq!(closed.len(), 2, "user_start + Interrupted assistant_done");
        assert!(
            closed.iter().all(|event| !event.live),
            "no live flag once every turn has a terminal"
        );
        assert!(
            closed[0].message_index.is_none(),
            "the user_start row never persists an anchor"
        );
        assert_eq!(
            closed[1].message_index,
            Some(4),
            "the done row persists the bound anchor for closed-record pairing"
        );
        assert_eq!(closed[1].status.as_deref(), Some("Interrupted"));
        assert!(
            !timing_has_active_turn(sid),
            "queue must be empty after finish"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 有效预约 epoch 的接线(2026-11-27 review 指控 6):命令从 EnginePool
    /// 解析当前预约 epoch 传入可测主体,有效轮被优先标记,迟登记的作废条目
    /// 不遮蔽。可测主体收 epoch(非 turn id),解析在 timing 侧
    /// (`preferred_live_turn`)完成——与生产形状一致。
    #[test]
    fn session_timeline_events_prefers_the_valid_reservation_epoch() {
        let (_env_guard, _env_restore) =
            crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timeline-preferred-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held via env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-preferred-epoch";
        let working = start_turn(sid);
        assert!(bind_turn_epoch(sid, &working, 7));
        let voided = start_turn(sid);
        assert!(bind_turn_epoch(sid, &voided, 3));

        let events =
            super::session_timeline_events(sid, Some(7)).expect("preferred-epoch timeline read");
        let flagged: Vec<&str> = events
            .iter()
            .filter(|event| event.live)
            .map(|event| event.turn_id.as_str())
            .collect();
        assert_eq!(
            flagged,
            vec![working.as_str()],
            "the valid reservation wins over the later-registered void entry"
        );
        assert_eq!(events.len(), 2);

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 生产可达的未命中(指控 6 的 round-4 接线修复):会话有有效预约 epoch、
    /// 但注册表里没有携带该 epoch 的条目时,读取面不得回落「最后一条开启行」
    /// ——此前 `and_then` 把这一态塌缩成 None,迟登记的作废条目会被标成 live。
    #[test]
    fn session_timeline_events_does_not_fall_back_on_an_unresolved_epoch() {
        let (_env_guard, _env_restore, tmp) = timing_home("unresolved");

        let sid = "session-unresolved-epoch";
        let voided = start_turn(sid);
        assert!(bind_turn_epoch(sid, &voided, 3));

        let events = super::session_timeline_events(sid, Some(9)).expect("unresolved read");
        assert_eq!(events.len(), 1);
        assert!(
            events.iter().all(|event| !event.live),
            "an unresolved reservation epoch must not fall back to the last open row"
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 门控的反向 pin(round-2 评审):注册表里没有这一轮时,无终态的
    /// user_start 是进程崩溃留下的孤儿,必须保持无标记——否则晚到的查看方
    /// 会把一个早已死掉的轮次渲染成「处理中」。这里不经 start_turn、直接
    /// 落一条无终态记录,注册表为空。
    #[tokio::test]
    async fn get_session_timeline_never_flags_an_orphan_open_turn() {
        let (_env_guard, _env_restore, tmp) = timing_home("orphan");

        let sid = "session-orphan-cmd-gate";
        let path = crate::platform::paths::session_timing_events(sid);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            concat!(
                r#"{"turn_id":"t-orphan","event":"user_start","timestamp":1,"ts":"1970-01-01T00:00:01Z"}"#,
                "\n",
            ),
        )
        .unwrap();
        assert!(
            !timing_has_active_turn(sid),
            "precondition: nothing is registered for this session"
        );

        let events = super::session_timeline_events(sid, None).expect("orphan timeline read");
        assert_eq!(events.len(), 1);
        assert!(
            !events[0].live,
            "an orphan open turn must NOT be flagged live"
        );
        assert_eq!(events[0].message_index, None);

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn session_timeline_events_reads_live_views_via_single_snapshot_helper() {
        let source = include_str!("timeline.rs");
        let start = source
            .find("fn session_timeline_events(")
            .expect("session_timeline_events must exist");
        let body = &source[start..];
        let end = body
            .find("\n}\n")
            .expect("session_timeline_events must have a closing brace")
            + 3;
        let body = crate::platform::test_support::comment_filtered(&body[..end]);
        assert!(
            body.contains("live_turn_snapshot(session_id, preferred_epoch)"),
            "session_timeline_events must consume the single-lock snapshot helper"
        );
        assert!(
            !body.contains("in_flight_turns(") && !body.contains("preferred_live_turn("),
            "session_timeline_events must not take two separate registry snapshots"
        );
    }

    #[test]
    fn session_timeline_events_marks_new_epoch_turn_after_old_turn_closed() {
        let (_env_guard, _env_restore, tmp) = timing_home("new-epoch-after-close");
        let sid = "session-new-epoch-after-close";

        let t1 = crate::features::assistant::timing::start_turn_registered(sid, Some(1), false);
        crate::features::assistant::timing::finish_turn_by_epoch(sid, 1, "Interrupted", None);
        let t2 = crate::features::assistant::timing::start_turn_registered(sid, Some(2), false);

        let events = super::session_timeline_events(sid, Some(2)).expect("timeline read");
        let flagged: Vec<&str> = events
            .iter()
            .filter(|event| event.live)
            .map(|event| event.turn_id.as_str())
            .collect();
        assert_eq!(flagged, vec![t2.as_str()]);
        assert!(
            events
                .iter()
                .filter(|event| event.turn_id == t1)
                .all(|event| !event.live)
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }
}

#[cfg(test)]
mod timeline_epoch_wiring_tests {
    /// get_session_timeline 必须把池查询的有效预约 epoch 真实传入可测主体
    /// (round-8 审:该接线此前无源码钉;退回 None 会让读取面静默回落
    /// 「最后一条开行」,正是 2026-11-27 指控 6 要击败的遮蔽规则)。
    #[test]
    fn get_session_timeline_wires_the_pool_generation_through() {
        let source = include_str!("timeline.rs");
        let start = source
            .find("pub async fn get_session_timeline")
            .expect("timeline command must exist");
        let body = &source[start..];
        let end = [
            "\n#[tauri::command]",
            "\n#[cfg(test)]",
            "\nfn ",
            "\npub async fn ",
            "\npub fn ",
        ]
        .iter()
        .filter_map(|delimiter| body.find(delimiter))
        .min()
        .map_or(body.len(), |offset| offset);
        let counted = crate::platform::test_support::comment_filtered(&body[..end]);
        let spawn_at = counted
            .find("tokio::task::spawn_blocking")
            .expect("command must spawn a blocking task");
        let query_at = counted
            .find("pool.current_turn_generation(&session_id)")
            .expect("the command must query the pool's current generation");
        assert!(
            query_at > spawn_at,
            "the preferred epoch must be queried inside the blocking task, not before spawn_blocking"
        );
        let wire_at = counted[query_at..]
            .find("session_timeline_events(&session_id, preferred_epoch)")
            .expect("the resolved epoch must be passed into the measurable body");
        assert!(wire_at > 0, "the wiring must follow the pool query");
    }
}
