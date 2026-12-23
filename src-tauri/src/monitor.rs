use crate::{
    bilibili,
    bilibili_guard::SubmissionGuard,
    clock, dm,
    http::{self, first, string, Account},
    notifications::{self, WechatConfig},
    tasks::{bilibili_guard_path, Outcome, TaskContext},
    ticket_platforms::{self, StockState as Availability},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{future::Future, time::Duration};

fn default_order_attempts() -> u32 {
    5
}

fn default_order_interval_ms() -> u64 {
    1000
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutoPurchase {
    unit_price: i64,
    count: u32,
    buyers: Vec<Value>,
    buyer: String,
    tel: String,
    #[serde(default)]
    deliver_info: Value,
    #[serde(default)]
    requires_delivery: bool,
    #[serde(default = "default_order_attempts")]
    max_attempts: u32,
    #[serde(default = "default_order_interval_ms")]
    interval_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    account: Value,
    project_id: String,
    screen_id: String,
    sku_id: String,
    #[serde(default)]
    date: String,
    #[serde(default)]
    pub end_at: i64,
    #[serde(default)]
    wechat: WechatConfig,
    #[serde(default)]
    purchase: Option<AutoPurchase>,
}

impl Config {
    fn bilibili_purchase_config(&self, purchase: &AutoPurchase) -> Result<Value, String> {
        let project_id = self
            .project_id
            .parse::<i64>()
            .map_err(|_| "项目编号无效")?;
        let screen_id = self.screen_id.parse::<i64>().map_err(|_| "场次编号无效")?;
        let sku_id = self.sku_id.parse::<i64>().map_err(|_| "票档编号无效")?;
        Ok(json!({
            "account": self.account,
            "projectId": project_id,
            "screenId": screen_id,
            "skuId": sku_id,
            "count": purchase.count,
            "unitPrice": purchase.unit_price,
            "buyers": purchase.buyers,
            "buyer": purchase.buyer,
            "tel": purchase.tel,
            "deliverInfo": purchase.deliver_info,
            "requiresDelivery": purchase.requires_delivery,
            "date": self.date,
        }))
    }
}

pub fn validate(value: &Value, platform: &str) -> Result<(), String> {
    let config: Config = serde_json::from_value(value.clone()).map_err(|_| "余票监控配置不完整")?;
    if !matches!(platform, "dm" | "bilibili") && !ticket_platforms::supported(platform) {
        return Err("不支持的监控平台".into());
    }
    if config.purchase.is_some() && platform != "bilibili" {
        return Err("仅 Bilibili 会员购监控支持发现余票后自动创建订单".into());
    }
    for id in [&config.project_id, &config.screen_id, &config.sku_id] {
        let valid = if ticket_platforms::supported(platform) {
            ticket_platforms::valid_id(id)
        } else {
            id.parse::<u64>()
                .is_ok_and(|id| id > 0 && id <= 9_007_199_254_740_991)
        };
        if !valid {
            return Err("请选择有效的活动、场次和票档".into());
        }
    }
    if config.end_at < 0 || config.date.len() > 32 {
        return Err("监控结束时间或活动日期无效".into());
    }
    config.wechat.validate()?;
    if ticket_platforms::supported(platform) {
        ticket_platforms::client(platform, &config.account)?;
        return Ok(());
    }
    let account: Account =
        serde_json::from_value(config.account.clone()).map_err(|_| "监控账号配置不完整")?;
    http::client(
        &account,
        if platform == "dm" {
            "https://m.damai.cn"
        } else {
            "https://show.bilibili.com"
        },
    )?;
    if platform == "dm" && http::cookie_value(&account.cookie, "_m_h5_tk").is_empty() {
        return Err("大麦 Cookie 缺少 _m_h5_tk，请重新获取".into());
    }
    if let Some(purchase) = &config.purchase {
        if !(1..=100).contains(&purchase.max_attempts) {
            return Err("下单尝试次数必须在 1–100 之间".into());
        }
        if !(300..=60_000).contains(&purchase.interval_ms) {
            return Err("下单重试间隔必须在 300–60000 毫秒之间".into());
        }
        bilibili::validate(&config.bilibili_purchase_config(purchase)?)?;
    }
    Ok(())
}

fn boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(v) => Some(*v),
        _ => match string(value).trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
    }
}

fn quantity(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| *n >= 0)
}

fn blocked_text(value: &str) -> bool {
    [
        "售罄",
        "售完",
        "缺货",
        "无票",
        "无货",
        "停售",
        "不可售",
        "不可购",
        "未开售",
        "未开始",
        "即将开售",
        "已结束",
        "已取消",
        "下架",
        "登记",
        "候补",
    ]
    .iter()
    .any(|word| value.contains(word))
}

fn future_sale(item: &Value, now: i64) -> bool {
    let value = quantity(first(item, &["sale_start", "saleStart"])).unwrap_or(0);
    let milliseconds = if value < 100_000_000_000 {
        value.saturating_mul(1000)
    } else {
        value
    };
    milliseconds > now
}

fn bili_state(item: &Value, now: i64) -> Availability {
    let flag = first(item, &["sale_flag", "saleFlag"]);
    let nested = first(flag, &["number", "sale_flag_number", "saleFlagNumber"]);
    let number = quantity(if nested.is_null() {
        first(item, &["sale_flag_number", "saleFlagNumber"])
    } else {
        nested
    });
    let label = if flag.is_string() {
        string(flag)
    } else {
        string(first(flag, &["display_name", "displayName"]))
    };
    let clickable = boolean(first(item, &["clickable", "canClick"]));
    let stock = quantity(first(item, &["num", "stock", "stock_num", "stockNum"]));
    if clickable == Some(false)
        || stock == Some(0)
        || future_sale(item, now)
        || blocked_text(&label)
        || matches!(
            number,
            Some(1 | 3 | 4 | 5 | 7 | 8 | 9 | 101 | 102 | 103 | 105 | 106)
        )
    {
        return Availability::Unavailable;
    }
    if stock.is_some_and(|n| n > 0)
        || matches!(number, Some(2 | 6))
        || ["立即购买", "预售中", "售票中"].contains(&label.as_str())
    {
        Availability::Available
    } else {
        Availability::Unknown
    }
}

fn bili_availability(
    raw: &Value,
    screen_id: &str,
    sku_id: &str,
    local_now: i64,
    offset_ms: i64,
) -> Result<Availability, String> {
    let now = local_now.saturating_add(offset_ms);
    let screens = first(raw, &["screen_list", "screenList"])
        .as_array()
        .ok_or("未返回有效场次列表")?;
    let Some(screen) = screens
        .iter()
        .find(|item| string(first(item, &["id", "screen_id", "screenId"])) == screen_id)
    else {
        return Ok(Availability::Unknown);
    };
    if bili_state(screen, now) == Availability::Unavailable {
        return Ok(Availability::Unavailable);
    }
    let tickets = first(screen, &["ticket_list", "ticketList"])
        .as_array()
        .ok_or("未返回有效票档列表")?;
    Ok(tickets
        .iter()
        .find(|item| string(first(item, &["id", "sku_id", "skuId"])) == sku_id)
        .map(|item| bili_state(item, now))
        .unwrap_or(Availability::Unknown))
}

fn damai_availability(raw: &Value, sku_id: &str) -> Result<Availability, String> {
    let tickets = raw["perform"]["skuList"]
        .as_array()
        .ok_or("未返回有效票档列表")?;
    let Some(ticket) = tickets.iter().find(|item| string(&item["skuId"]) == sku_id) else {
        return Ok(Availability::Unknown);
    };
    let tags = ticket["tags"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| string(&item["tagDesc"]))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let label = string(first(ticket, &["buyBtnText", "statusText"]));
    let stock = quantity(first(
        ticket,
        &["salableQuantity", "quantity", "skuQuantity"],
    ));
    if stock == Some(0)
        || boolean(&ticket["enable"]) == Some(false)
        || blocked_text(&tags)
        || blocked_text(&label)
        || boolean(&raw["perform"]["enable"]) == Some(false)
    {
        return Ok(Availability::Unavailable);
    }
    Ok(if stock.is_some_and(|n| n > 0) {
        Availability::Available
    } else {
        Availability::Unknown
    })
}

async fn query(config: &Config, platform: &str, offset_ms: i64) -> Result<Availability, String> {
    if ticket_platforms::supported(platform) {
        return ticket_platforms::availability(
            platform,
            &config.account,
            &config.project_id,
            &config.screen_id,
            &config.sku_id,
        )
        .await;
    }
    let account: Account =
        serde_json::from_value(config.account.clone()).map_err(|_| "监控账号配置不完整")?;
    if platform == "dm" {
        let raw =
            dm::dm_tickets(account, config.project_id.clone(), config.screen_id.clone()).await?;
        damai_availability(&raw, &config.sku_id)
    } else {
        let id = config
            .project_id
            .parse::<i64>()
            .map_err(|_| "项目编号无效")?;
        let raw = if config.date.is_empty() {
            bilibili::bili_project(account, id).await?
        } else {
            bilibili::bili_screens(account, id, config.date.clone()).await?
        };
        bili_availability(
            &raw,
            &config.screen_id,
            &config.sku_id,
            clock::now_ms(),
            offset_ms,
        )
    }
}

async fn poll_from<Q, F, R>(
    start_attempt: u32,
    interval: u64,
    max_attempts: u32,
    mut query: Q,
    mut report: R,
) -> Result<(bool, u32), String>
where
    Q: FnMut() -> F,
    F: Future<Output = Result<Availability, String>>,
    R: FnMut(u32, &str),
{
    let mut attempt: u32 = start_attempt;
    let mut errors: u32 = 0;
    loop {
        if max_attempts > 0 && attempt >= max_attempts {
            return Ok((false, attempt));
        }
        attempt = attempt.saturating_add(1);
        let result = query().await;
        let message = match result {
            Ok(Availability::Available) => {
                report(attempt, "发现可购票档，正在处理通知");
                return Ok((true, attempt));
            }
            Ok(state) => {
                errors = 0;
                if state == Availability::Unavailable {
                    "暂无可购余票，继续监控"
                } else {
                    "票档状态未知，等待下一次查询"
                }
                .to_string()
            }
            Err(_) => {
                errors += 1;
                if errors >= 5 {
                    report(attempt, "连续 5 次查询失败，监控停止");
                    return Err(
                        "连续 5 次查询失败，监控已停止；请检查网络、Cookie / Token 和官方页面是否需要验证"
                            .into(),
                    );
                }
                format!("查询失败（连续 {errors}/5 次），稍后重试；请检查网络和登录状态")
            }
        };
        report(attempt, &message);
        if max_attempts > 0 && attempt >= max_attempts {
            return Ok((false, attempt));
        }
        let delay = if errors > 0 {
            interval
                .saturating_mul(1 << errors)
                .min(300_000)
                .max(interval)
        } else {
            interval
        };
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

#[cfg(test)]
async fn poll<Q, F, R>(
    interval: u64,
    max_attempts: u32,
    query: Q,
    report: R,
) -> Result<bool, String>
where
    Q: FnMut() -> F,
    F: Future<Output = Result<Availability, String>>,
    R: FnMut(u32, &str),
{
    poll_from(0, interval, max_attempts, query, report)
        .await
        .map(|(found, _)| found)
}

pub fn project_url(platform: &str, project_id: &str) -> String {
    match platform {
        "dm" => format!("https://m.damai.cn/damai/detail/item.html?itemId={project_id}"),
        "bilibili" => format!("https://show.bilibili.com/platform/detail.html?id={project_id}"),
        "maoyan" => format!("https://show.maoyan.com/qqw/#/detail/{project_id}"),
        "fenwandao" => "https://m.livelab.com.cn/".into(),
        "piaoxingqiu" => format!("https://m.piaoxingqiu.com/content/{project_id}"),
        _ => String::new(),
    }
}

const AUTO_PURCHASE_FAILURE_NOTICE_COOLDOWN_MS: i64 = 180_000;

fn is_retryable_auto_purchase_error(error: &str) -> bool {
    ![
        "任务参数无效",
        "观演人信息无效",
        "登录状态失效",
        "请先填写 Cookie",
        "代理",
        "限购",
        "无法找到应用数据目录",
        "项目编号无效",
        "场次编号无效",
        "票档编号无效",
    ]
    .iter()
    .any(|needle| error.contains(needle))
}

fn finish_auto_purchase(result: Result<Outcome, String>, project_id: &str) -> Outcome {
    let fallback_url = project_url("bilibili", project_id);
    match result {
        Ok(mut outcome) => {
            outcome.ticket_found = true;
            if outcome.order_url.is_none() {
                outcome.order_url = Some(fallback_url);
            }
            outcome
        }
        Err(error) => Outcome {
            status: "failed",
            message: format!("发现可购票档，但自动下单失败：{error}"),
            order_url: Some(fallback_url),
            ticket_found: true,
        },
    }
}

async fn reserve_auto_purchase_guard(path: &std::path::Path) -> Result<SubmissionGuard, String> {
    for attempt in 0..5 {
        match SubmissionGuard::reserve_auto_purchase(path) {
            Ok(guard) => return Ok(guard),
            Err(error) if error.contains("提交在途") && attempt < 4 => {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(error) => return Err(error),
        }
    }
    SubmissionGuard::reserve_auto_purchase(path)
}

async fn run_auto_purchase_waves<Q, QF, P, PF, N, NF, R>(
    interval_ms: u64,
    max_attempts: u32,
    end_at: i64,
    offset_ms: i64,
    project_id: &str,
    mut query_fn: Q,
    mut purchase_fn: P,
    mut notify_wave_failure: N,
    mut report: R,
) -> Result<Outcome, String>
where
    Q: FnMut() -> QF,
    QF: Future<Output = Result<Availability, String>>,
    P: FnMut(u32) -> PF,
    PF: Future<Output = Result<Outcome, String>>,
    N: FnMut(String) -> NF,
    NF: Future<Output = ()>,
    R: FnMut(u32, &str),
{
    let mut checks: u32 = 0;
    let mut attempted_wave = false;
    let mut last_failure_notice_at: Option<i64> = None;

    loop {
        if max_attempts > 0 && checks >= max_attempts {
            return Ok(Outcome {
                status: "completed",
                message: if attempted_wave {
                    "监控已结束，未成功创建订单"
                } else {
                    "监控已结束，未发现可购余票"
                }
                .into(),
                order_url: None,
                ticket_found: false,
            });
        }
        let (found, next_checks) = {
            if end_at > 0 {
                let delay = clock::delay_ms(end_at, offset_ms, clock::now_ms());
                if delay == 0 {
                    (false, checks)
                } else {
                    let polling = poll_from(
                        checks,
                        interval_ms,
                        max_attempts,
                        &mut query_fn,
                        &mut report,
                    );
                    tokio::time::timeout(Duration::from_millis(delay), polling)
                        .await
                        .unwrap_or(Ok((false, checks)))?
                }
            } else {
                poll_from(
                    checks,
                    interval_ms,
                    max_attempts,
                    &mut query_fn,
                    &mut report,
                )
                .await?
            }
        };
        checks = next_checks;
        if !found {
            return Ok(Outcome {
                status: "completed",
                message: if attempted_wave {
                    "监控已结束，未成功创建订单"
                } else {
                    "监控已结束，未发现可购余票"
                }
                .into(),
                order_url: None,
                ticket_found: false,
            });
        }

        attempted_wave = true;
        report(checks, "发现可购票档，正在自动创建订单");
        match purchase_fn(checks).await {
            Ok(outcome) => return Ok(finish_auto_purchase(Ok(outcome), project_id)),
            Err(error) => {
                let remaining_ms = if end_at > 0 {
                    clock::delay_ms(end_at, offset_ms, clock::now_ms())
                } else {
                    interval_ms
                };
                let can_continue = is_retryable_auto_purchase_error(&error)
                    && (max_attempts == 0 || checks < max_attempts)
                    && (end_at == 0 || remaining_ms > 0);
                if !can_continue {
                    return Ok(finish_auto_purchase(Err(error), project_id));
                }
                let now = clock::now_ms();
                let should_send_notice = last_failure_notice_at
                    .is_none_or(|last| now.saturating_sub(last) >= AUTO_PURCHASE_FAILURE_NOTICE_COOLDOWN_MS);
                if should_send_notice {
                    last_failure_notice_at = Some(now);
                    notify_wave_failure(error.clone()).await;
                }
                report(
                    checks,
                    &format!("发现可购票档，但本轮自动下单未成功（{error}），继续监控下一波余票"),
                );
                let sleep_ms = if end_at > 0 {
                    interval_ms.min(remaining_ms)
                } else {
                    interval_ms
                };
                if sleep_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
                }
            }
        }
    }
}

pub async fn run(context: &TaskContext) -> Result<Outcome, String> {
    let config: Config =
        serde_json::from_value(context.request.config.clone()).map_err(|_| "监控配置不完整")?;
    if let Some(purchase) = &config.purchase {
        let project_id = config.project_id.clone();
        let title = context.request.title.clone();
        let wechat = config.wechat.clone();
        let app = context.app.clone();
        return run_auto_purchase_waves(
            context.request.interval_ms,
            context.request.max_attempts,
            config.end_at,
            context.request.offset_ms,
            &project_id,
            || {
                query(
                    &config,
                    &context.request.platform,
                    context.request.offset_ms,
                )
            },
            |_| async {
                let guard_path = bilibili_guard_path(&context.app)?;
                let guard = reserve_auto_purchase_guard(&guard_path).await?;
                let purchase_config = config.bilibili_purchase_config(purchase)?;
                let mut order_request = context.request.clone();
                order_request.mode = "purchase".into();
                order_request.max_attempts = purchase.max_attempts;
                order_request.interval_ms = purchase.interval_ms;
                order_request.config = purchase_config;
                let order_context = TaskContext {
                    app: context.app.clone(),
                    manager: context.manager.clone(),
                    request: order_request,
                };
                bilibili::run_without_preflight(&order_context, guard).await
            },
            |error| {
                let app = app.clone();
                let wechat = wechat.clone();
                let title = title.clone();
                let url = project_url("bilibili", &project_id);
                async move {
                    if !wechat.enabled || wechat.validate().is_err() {
                        return;
                    }
                    let message = format!(
                        "【Tickets 余票/自动下单提醒】\n哔哩哔哩会员购\n{title}\n检测到可购票档，本轮自动下单未成功，已继续监控下一波余票。\n原因：{error}\n{url}"
                    );
                    let _ = notifications::send(&app, &wechat, &message).await;
                }
            },
            |attempt, message| context.report("running", message, attempt, None),
        )
        .await;
    }
    let polling = poll_from(
        0,
        context.request.interval_ms,
        context.request.max_attempts,
        || {
            query(
                &config,
                &context.request.platform,
                context.request.offset_ms,
            )
        },
        |attempt, message| context.report("running", message, attempt, None),
    );
    let (found, _) = if config.end_at > 0 {
        let delay = clock::delay_ms(config.end_at, context.request.offset_ms, clock::now_ms());
        if delay == 0 {
            (false, 0)
        } else {
            tokio::time::timeout(Duration::from_millis(delay), polling)
                .await
                .unwrap_or(Ok((false, 0)))?
        }
    } else {
        polling.await?
    };
    if !found {
        return Ok(Outcome {
            status: "completed",
            message: "监控已结束，未发现可购余票".into(),
            order_url: None,
            ticket_found: false,
        });
    }
    let url = project_url(&context.request.platform, &config.project_id);
    Ok(Outcome {
        status: "found",
        message: "发现可购票档，监控已结束，请前往官方页面确认".into(),
        order_url: Some(url),
        ticket_found: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn new_platform_monitors_validate_the_selected_tier_credentials_and_notifications() {
        let mut config = json!({
            "account":{"cookie":"", "token":"user-token"},
            "projectId":"event-1", "screenId":"session-2", "skuId":"tier-3",
            "wechat":{"enabled":true,"accountId":"bot-id","target":"owner@im.wechat"},
        });
        for platform in ["maoyan", "fenwandao", "piaoxingqiu"] {
            assert!(validate(&config, platform).is_ok());
        }
        config["wechat"]["target"] = json!("");
        assert!(validate(&config, "piaoxingqiu").is_err());
        config["wechat"]["enabled"] = json!(false);
        config["account"]["token"] = json!("");
        assert!(validate(&config, "maoyan").is_err());
        assert!(validate(&config, "fenwandao").is_err());
        assert!(validate(&config, "piaoxingqiu").is_ok());
        config["skuId"] = json!("");
        assert!(validate(&config, "piaoxingqiu").is_err());
        config["skuId"] = json!("tier-3");
        config["screenId"] = json!("../other");
        assert!(validate(&config, "piaoxingqiu").is_err());
    }

    #[test]
    fn bili_requires_positive_evidence_and_honors_unavailable_states() {
        for ticket in [json!({}), json!({"clickable":true}), json!({"num":-1})] {
            assert_eq!(bili_state(&ticket, 1), Availability::Unknown);
        }
        for ticket in [
            json!({"num":2}),
            json!({"saleFlagNumber":6}),
            json!({"sale_flag":{"number":2}}),
        ] {
            assert_eq!(bili_state(&ticket, 1), Availability::Available);
        }
        for ticket in [
            json!({"num":0,"saleFlagNumber":2}),
            json!({"num":2,"clickable":false}),
            json!({"num":2,"saleFlagNumber":4}),
            json!({"num":2,"sale_start":999}),
        ] {
            assert_eq!(bili_state(&ticket, 1), Availability::Unavailable);
        }
    }

    #[test]
    fn bili_matches_both_ids_and_both_api_formats() {
        for raw in [
            json!({"screenList":[{"screenId":1,"ticketList":[{"skuId":2,"num":"3"}]}]}),
            json!({"screen_list":[{"id":1,"ticket_list":[{"id":2,"num":"3"}]}]}),
        ] {
            assert_eq!(
                bili_availability(&raw, "1", "2", 1, 0).unwrap(),
                Availability::Available
            );
            assert_eq!(
                bili_availability(&raw, "1", "3", 1, 0).unwrap(),
                Availability::Unknown
            );
            assert_eq!(
                bili_availability(&raw, "3", "2", 1, 0).unwrap(),
                Availability::Unknown
            );
        }
        assert!(bili_availability(&json!({}), "1", "2", 1, 0).is_err());
    }

    #[test]
    fn bili_sale_time_uses_the_same_clock_offset_as_the_schedule() {
        let sale_start = 1_800_000_000_000_i64;
        for (local_now, offset_ms) in [
            (sale_start - 90_000, 120_000),
            (sale_start + 90_000, -120_000),
        ] {
            for (field, value) in [("sale_start", sale_start / 1000), ("saleStart", sale_start)] {
                let raw = json!({"screen_list":[{"id":1,"ticket_list":[{
                    "id":2,"num":3,"sale_flag":{"number":2},field:value,
                }]}]});
                let expected = if clock::delay_ms(sale_start, offset_ms, local_now) == 0 {
                    Availability::Available
                } else {
                    Availability::Unavailable
                };
                assert_eq!(
                    bili_availability(&raw, "1", "2", local_now, offset_ms).unwrap(),
                    expected,
                );
                assert_ne!(
                    bili_availability(&raw, "1", "2", local_now, 0).unwrap(),
                    expected,
                );
            }
        }
    }

    #[test]
    fn damai_does_not_confuse_purchase_limits_or_missing_stock_with_inventory() {
        let check =
            |ticket| damai_availability(&json!({"perform":{"skuList":[ticket]}}), "2").unwrap();
        assert_eq!(
            check(json!({"skuId":2,"limitQuantity":6,"enable":true})),
            Availability::Unknown
        );
        assert_eq!(
            check(json!({"skuId":2,"quantity":"2"})),
            Availability::Available
        );
        assert_eq!(
            check(json!({"skuId":2,"quantity":"0"})),
            Availability::Unavailable
        );
        assert_eq!(
            check(json!({"skuId":2,"quantity":2,"tags":[{"tagDesc":"缺货登记"}]})),
            Availability::Unavailable
        );
        assert_eq!(
            check(json!({"skuId":2,"quantity":2,"enable":"false"})),
            Availability::Unavailable
        );
    }

    #[tokio::test]
    async fn polling_recovers_and_stops_on_first_available_result() {
        let mut results = vec![
            Ok(Availability::Unavailable),
            Err("secret upstream body".into()),
            Ok(Availability::Unknown),
            Ok(Availability::Available),
        ]
        .into_iter();
        let mut reports = Vec::new();
        assert!(poll(
            0,
            10,
            || std::future::ready(results.next().unwrap()),
            |attempt, message| reports.push((attempt, message.to_string()))
        )
        .await
        .unwrap());
        assert_eq!(reports.last().unwrap().0, 4);
        assert!(!format!("{reports:?}").contains("secret"));
    }

    #[tokio::test]
    async fn polling_limits_and_repeated_errors_terminate() {
        let mut count = 0;
        assert!(!poll(
            0,
            2,
            || std::future::ready(Ok(Availability::Unavailable)),
            |n, _| count = n
        )
        .await
        .unwrap());
        assert_eq!(count, 2);
        let error = poll(
            0,
            0,
            || std::future::ready(Err("private cookie".into())),
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(error.contains("连续 5 次"));
        assert!(!error.contains("private"));
    }

    #[tokio::test]
    async fn deadline_drops_polling_before_another_query() {
        let mut checks = 0;
        let result = tokio::time::timeout(
            Duration::from_millis(5),
            poll(
                1000,
                0,
                || {
                    checks += 1;
                    std::future::ready(Ok(Availability::Unavailable))
                },
                |_, _| {},
            ),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(checks, 1);
    }

    #[test]
    fn bilibili_auto_purchase_monitor_validates_purchase_fields_and_platform() {
        let valid_purchase = json!({
            "unitPrice": 10800,
            "count": 1,
            "buyers": [{"id": 1, "name": "张三", "personal_id": "110101199001011234"}],
            "buyer": "张三",
            "tel": "13800000000",
            "deliverInfo": {},
            "requiresDelivery": false,
            "maxAttempts": 5,
            "intervalMs": 1000
        });
        let config = json!({
            "account": {"cookie": "SESSDATA=abc; bili_jct=def"},
            "projectId": "1008877",
            "screenId": "1045642",
            "skuId": "2001189",
            "date": "2026-12-26",
            "endAt": 0,
            "purchase": valid_purchase
        });
        assert!(validate(&config, "bilibili").is_ok());
        assert!(validate(&config, "dm").unwrap_err().contains("仅 Bilibili"));

        let mut missing_cookie = config.clone();
        missing_cookie["account"]["cookie"] = json!("buvid3=only");
        assert!(validate(&missing_cookie, "bilibili").unwrap_err().contains("SESSDATA"));

        let mut bad_attempts = config.clone();
        bad_attempts["purchase"]["maxAttempts"] = json!(0);
        assert!(validate(&bad_attempts, "bilibili").unwrap_err().contains("尝试次数"));
    }

    #[test]
    fn finish_auto_purchase_marks_ticket_found_and_attaches_fallback_url() {
        let failed = finish_auto_purchase(Err("已达到尝试次数上限：库存不足".into()), "1008877");
        assert_eq!(failed.status, "failed");
        assert!(failed.ticket_found);
        assert_eq!(
            failed.message,
            "发现可购票档，但自动下单失败：已达到尝试次数上限：库存不足"
        );
        assert_eq!(
            failed.order_url.as_deref(),
            Some("https://show.bilibili.com/platform/detail.html?id=1008877")
        );

        let action = finish_auto_purchase(
            Ok(Outcome::action(
                "请在官方购票页完成人机验证",
                "https://show.bilibili.com/orderlist".into(),
            )),
            "1008877",
        );
        assert_eq!(action.status, "needs_action");
        assert!(action.ticket_found);
        assert_eq!(
            action.order_url.as_deref(),
            Some("https://show.bilibili.com/orderlist")
        );

        let succeeded = finish_auto_purchase(
            Ok(Outcome {
                status: "succeeded",
                message: "订单已创建".into(),
                order_url: Some(
                    "https://show.bilibili.com/platform/orderDetail.html?order_id=999".into(),
                ),
                ticket_found: false,
            }),
            "1008877",
        );
        assert_eq!(succeeded.status, "succeeded");
        assert!(succeeded.ticket_found);
        assert_eq!(
            succeeded.order_url.as_deref(),
            Some("https://show.bilibili.com/platform/orderDetail.html?order_id=999")
        );
    }

    #[tokio::test]
    async fn auto_purchase_resumes_polling_after_out_of_stock_and_succeeds_on_next_wave() {
        let mut queries = vec![
            Ok(Availability::Unavailable),
            Ok(Availability::Available),
            Ok(Availability::Unavailable),
            Ok(Availability::Available),
        ]
        .into_iter();
        let mut attempts = vec![
            Err("已达到尝试次数上限：库存不足".into()),
            Ok(Outcome {
                status: "succeeded",
                message: "订单已创建，请前往会员购完成支付".into(),
                order_url: Some(
                    "https://show.bilibili.com/platform/orderDetail.html?order_id=888".into(),
                ),
                ticket_found: false,
            }),
        ]
        .into_iter();
        let mut notices = Vec::new();
        let mut reports = Vec::new();
        let outcome = run_auto_purchase_waves(
            0,
            0,
            0,
            0,
            "1008877",
            || std::future::ready(queries.next().unwrap()),
            |_| std::future::ready(attempts.next().unwrap()),
            |err| {
                notices.push(err);
                std::future::ready(())
            },
            |check, message| reports.push((check, message.to_string())),
        )
        .await
        .unwrap();
        assert_eq!(outcome.status, "succeeded");
        assert!(outcome.ticket_found);
        assert_eq!(
            outcome.order_url.as_deref(),
            Some("https://show.bilibili.com/platform/orderDetail.html?order_id=888")
        );
        assert_eq!(notices, vec!["已达到尝试次数上限：库存不足"]);
        assert!(reports.iter().any(|(check, msg)| *check == 2 && msg.contains("继续监控下一波余票")));
        assert_eq!(reports.last().unwrap().0, 4);
    }

    #[tokio::test]
    async fn auto_purchase_stops_immediately_on_needs_action_without_resuming() {
        let mut query_calls = 0;
        let outcome = run_auto_purchase_waves(
            0,
            0,
            0,
            0,
            "1008877",
            || {
                query_calls += 1;
                std::future::ready(Ok(Availability::Available))
            },
            |_| {
                std::future::ready(Ok(Outcome::action(
                    "请在官方购票页完成人机验证",
                    "https://mall.bilibili.com/neul-next/ticket-renovation/detail.html?id=1008877"
                        .into(),
                )))
            },
            |_| std::future::ready(()),
            |_, _| {},
        )
        .await
        .unwrap();
        assert_eq!(query_calls, 1);
        assert_eq!(outcome.status, "needs_action");
        assert!(outcome.ticket_found);
    }

    #[tokio::test]
    async fn auto_purchase_throttles_repeated_wave_failure_notices_and_stops_at_max_attempts() {
        let mut notices = Vec::new();
        let outcome = run_auto_purchase_waves(
            0,
            3,
            0,
            0,
            "1008877",
            || std::future::ready(Ok(Availability::Available)),
            |_| std::future::ready(Err("已达到尝试次数上限：库存不足".into())),
            |err| {
                notices.push(err);
                std::future::ready(())
            },
            |_, _| {},
        )
        .await
        .unwrap();
        assert_eq!(outcome.status, "failed");
        assert!(outcome.ticket_found);
        assert_eq!(notices.len(), 1);
    }
}
