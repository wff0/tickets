use crate::{
    bilibili_guard::{SubmissionGuard, CHECK_ORDER},
    clock,
    http::{self, first, number, string, Account},
    tasks::{Outcome, TaskContext},
};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};

const SHOW: &str = "https://show.bilibili.com";
const MALL: &str = "https://mall.bilibili.com";
const ORDERS: &str = "https://show.bilibili.com/orderlist";

pub fn code(response: &Value) -> i64 {
    let code = first(response, &["errno", "code"]);
    code.as_i64()
        .or_else(|| code.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(-1)
}

fn message(response: &Value) -> String {
    let raw = string(first(response, &["msg", "message"]));
    let hint = match code(response) {
        -101 => "登录已过期，请重新填写 Cookie",
        100044 | -352 => "请在官方购票页完成人机验证，再重新启动任务",
        100003 | 100079 => "已存在购买订单或达到限购数量",
        100048 => "已有未完成订单，请先前往支付",
        100051 => "订单凭证已过期",
        100034 => "票价已变化，请重新加载票档并确认价格",
        100041 => "尚未到开售时间",
        100009 => "库存不足",
        100001 => "暂无可售票或登录状态异常",
        100016 | 100017 | 100039 => "当前项目或票档已停止销售",
        3 | 221 | 900001 | 900002 => "请求较多，稍后重试",
        _ => "购票请求未成功",
    };
    if raw.is_empty() {
        format!("{hint}（{}）", code(response))
    } else {
        format!("{hint}：{raw}（{}）", code(response))
    }
}

fn data(response: Value) -> Result<Value, String> {
    if code(&response) != 0 || response["success"] == false {
        return Err(message(&response));
    }
    if !response["data"].is_object() {
        return Err("接口未返回有效数据".into());
    }
    Ok(response["data"].clone())
}

fn project_data(response: Value) -> Result<Value, String> {
    if response.get("code").is_none()
        && response.get("errno").is_none()
        && response["success"] == true
        && response["data"].is_object()
    {
        Ok(response["data"].clone())
    } else {
        data(response)
    }
}

async fn project(client: &Client, project_id: i64) -> Result<Value, String> {
    let new = http::json(
        client
            .post(format!("{MALL}/mall-search-items/items_detail/info"))
            .header("origin", MALL)
            .header(
                "referer",
                format!("{MALL}/neul-next/ticket-renovation/detail.html?id={project_id}"),
            )
            .json(&json!({ "itemsId": project_id, "itemsDetailPageType": 3 })),
    )
    .await
    .and_then(project_data);
    match new {
        Ok(value)
            if first(&value, &["screenList", "screen_list"])
                .as_array()
                .is_some_and(|s| !s.is_empty()) =>
        {
            Ok(value)
        }
        _ => data(
            http::json(
                client
                    .get(format!("{SHOW}/api/ticket/project/getV2"))
                    .query(&[
                        ("version", "134".to_string()),
                        ("id", project_id.to_string()),
                        ("project_id", project_id.to_string()),
                    ]),
            )
            .await?,
        ),
    }
}

#[tauri::command]
pub async fn bili_search(account: Account, keyword: String, page: u32) -> Result<Value, String> {
    let keyword = keyword.trim();
    if keyword.is_empty() {
        return Err("请输入搜索关键词".into());
    }
    if page == 0 {
        return Err("搜索页码必须从 1 开始".into());
    }
    data(
        http::json(
            http::client(&account, MALL)?
                .get(format!("{SHOW}/api/ticket/search/list"))
                .query(&[
                    ("version", "133".to_string()),
                    ("page", page.to_string()),
                    ("pagesize", "20".to_string()),
                    ("platform", "web".to_string()),
                    ("keyword", keyword.to_string()),
                    ("cityid", String::new()),
                    ("location", String::new()),
                ]),
        )
        .await?,
    )
}

#[tauri::command]
pub async fn bili_project(account: Account, project_id: i64) -> Result<Value, String> {
    if project_id <= 0 {
        return Err("请输入有效的项目编号".into());
    }
    project(&http::client(&account, SHOW)?, project_id).await
}

#[tauri::command]
pub async fn bili_buyers(account: Account, project_id: i64) -> Result<Value, String> {
    let value = data(
        http::json(
            http::client(&account, SHOW)?
                .get(format!("{SHOW}/api/ticket/buyer/list"))
                .query(&[
                    ("is_default", "".into()),
                    ("projectId", project_id.to_string()),
                ]),
        )
        .await?,
    )?;
    value
        .get("list")
        .filter(|v| v.is_array())
        .cloned()
        .ok_or("未返回观演人列表，请先在会员购添加实名信息".into())
}

#[tauri::command]
pub async fn bili_addresses(account: Account) -> Result<Value, String> {
    let value = data(
        http::json(http::client(&account, SHOW)?.get(format!("{SHOW}/api/ticket/addr/list")))
            .await?,
    )?;
    Ok(value["addr_list"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into())
}

fn info_by_date_data(response: Value) -> Result<Option<Value>, String> {
    if code(&response) != 0 || response["success"] == false {
        return Err(message(&response));
    }
    if response["data"].is_null() {
        return Ok(None);
    }
    if !response["data"].is_object() {
        return Err("接口未返回有效数据".into());
    }
    Ok(Some(response["data"].clone()))
}

fn beijing_date(value: &Value) -> Option<String> {
    let raw = integer(value)?;
    if raw <= 0 {
        return None;
    }
    let seconds = if raw < 100_000_000_000 {
        raw
    } else {
        raw / 1000
    };
    let days = (seconds + 8 * 3600).div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

fn contains_date(text: &str, date: &str) -> bool {
    let text = text.trim();
    text.match_indices(date).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + date.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_digit()) && !after.is_some_and(|c| c.is_ascii_digit())
    })
}

fn screen_matches_date(screen: &Value, date: &str) -> bool {
    let date = date.trim();
    if date.is_empty() {
        return true;
    }
    if contains_date(
        &string(first(screen, &["start_time_str", "startTimeStr"])),
        date,
    ) {
        return true;
    }
    if beijing_date(first(screen, &["start_time", "startTime"])).as_deref() == Some(date) {
        return true;
    }
    ["dateStr", "date_str", "name", "screen_name", "screenName"]
        .iter()
        .any(|key| contains_date(&string(&screen[*key]), date))
}

fn screens_from_project(detail: &Value, date: &str) -> Result<Value, String> {
    let screens = first(detail, &["screenList", "screen_list"])
        .as_array()
        .ok_or_else(|| "接口未返回有效数据".to_string())?;
    let matched: Vec<Value> = screens
        .iter()
        .filter(|screen| screen_matches_date(screen, date))
        .cloned()
        .collect();
    if matched.is_empty() {
        return Err("未找到所选日期的场次".into());
    }
    Ok(json!({ "screen_list": matched }))
}

async fn screens(client: &Client, project_id: i64, date: &str) -> Result<Value, String> {
    let response = http::json(
        client
            .get(format!("{SHOW}/api/ticket/project/infoByDate"))
            .query(&[("id", project_id.to_string()), ("date", date.to_string())]),
    )
    .await?;
    // Some events return empty data from infoByDate while the detail endpoint already includes screens.
    if let Some(value) = info_by_date_data(response)? {
        if first(&value, &["screenList", "screen_list"])
            .as_array()
            .is_some_and(|s| !s.is_empty())
        {
            return Ok(value);
        }
        return match project(client, project_id).await {
            Ok(detail) => match screens_from_project(&detail, date) {
                Ok(filtered) => Ok(filtered),
                Err(_) => Ok(value),
            },
            Err(_) => Ok(value),
        };
    }
    let detail = project(client, project_id).await?;
    screens_from_project(&detail, date)
}

#[tauri::command]
pub async fn bili_screens(
    account: Account,
    project_id: i64,
    date: String,
) -> Result<Value, String> {
    screens(&http::client(&account, SHOW)?, project_id, &date).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    account: Account,
    project_id: i64,
    screen_id: i64,
    sku_id: i64,
    count: u32,
    unit_price: i64,
    buyers: Vec<Value>,
    buyer: String,
    tel: String,
    #[serde(default)]
    deliver_info: Value,
    #[serde(default)]
    requires_delivery: bool,
    #[serde(default)]
    date: String,
}

pub fn validate(value: &Value) -> Result<(), String> {
    let config: Config =
        serde_json::from_value(value.clone()).map_err(|_| "Bilibili 任务配置不完整")?;
    if config.project_id <= 0 || config.screen_id <= 0 || config.sku_id <= 0 {
        return Err("请选择有效的项目、场次和票档".into());
    }
    if config.unit_price <= 0 || config.unit_price > 100_000_000 {
        return Err("票价无效，请重新加载商品".into());
    }
    if config.count == 0 || config.count > 20 || config.buyers.len() != config.count as usize {
        return Err("购买数量必须与观演人数一致，且最多 20 张".into());
    }
    let mut ids = std::collections::HashSet::new();
    for buyer in &config.buyers {
        let id = string(&buyer["id"]);
        if id.is_empty()
            || !ids.insert(id)
            || string(&buyer["name"]).is_empty()
            || string(&buyer["personal_id"]).is_empty()
        {
            return Err("所选观演人信息不完整或重复，请重新加载实名信息".into());
        }
    }
    if config.buyer.trim().is_empty()
        || config.tel.len() < 6
        || !config.tel.chars().all(|c| c.is_ascii_digit() || c == '+')
    {
        return Err("请填写联系人姓名和有效电话".into());
    }
    if config.requires_delivery
        && (number(&config.deliver_info["addr_id"]) <= 0
            || string(&config.deliver_info["addr"]).is_empty())
    {
        return Err("该票档需要配送，请选择收货地址".into());
    }
    if http::cookie_value(&config.account.cookie, "SESSDATA").is_empty()
        || http::cookie_value(&config.account.cookie, "bili_jct").is_empty()
    {
        return Err(
            "Cookie 缺少 SESSDATA 或 bili_jct，请从已登录的 Bilibili 页面重新获取完整 Cookie"
                .into(),
        );
    }
    http::client(&config.account, SHOW)?;
    Ok(())
}

fn selected_ticket<'a>(payload: &'a Value, config: &Config) -> Option<(&'a Value, &'a Value)> {
    let screens = first(payload, &["screenList", "screen_list"]).as_array()?;
    let screen = screens
        .iter()
        .find(|s| number(first(s, &["id", "screenId", "screen_id"])) == config.screen_id)?;
    let tickets = first(screen, &["ticketList", "ticket_list"]).as_array()?;
    let ticket = tickets
        .iter()
        .find(|s| number(first(s, &["id", "skuId", "sku_id"])) == config.sku_id)?;
    Some((screen, ticket))
}

fn ticket_price(screen: &Value, ticket: &Value) -> i64 {
    number(first(ticket, &["price", "ticketPrice", "ticket_price"]))
        + number(first(screen, &["expressFee", "express_fee"])).max(0)
}

fn sale_status(item: &Value) -> i64 {
    let flag = first(item, &["sale_flag", "saleFlag"]);
    let nested = first(flag, &["number", "sale_flag_number", "saleFlagNumber"]);
    let status = if nested.is_null() {
        first(item, &["sale_flag_number", "saleFlagNumber"])
    } else {
        nested
    };
    number(status)
}

fn unavailable(item: &Value) -> bool {
    let clickable = first(item, &["clickable", "canClick"]);
    let text = string(clickable).trim().to_ascii_lowercase();
    if *clickable == true || matches!(text.as_str(), "1" | "true") {
        return false;
    }
    if *clickable == false || matches!(text.as_str(), "0" | "false") {
        return true;
    }
    matches!(
        sale_status(item),
        1 | 3 | 4 | 5 | 7 | 8 | 9 | 101 | 102 | 103 | 105 | 106
    )
}

fn not_started(item: &Value) -> bool {
    unavailable(item) && matches!(sale_status(item), 1 | 101)
}

fn is_terminal(errno: i64) -> bool {
    matches!(
        errno,
        -101 | -111 | -352 | 100044 | 100003 | 100048 | 100079 | 100034 | 100016 | 100017 | 100039
    )
}

fn integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

fn order_code(response: &Value) -> Option<i64> {
    let fields = ["errno", "code"];
    let code = integer(first(response, &fields))?;
    if fields.iter().any(|key| {
        response
            .get(key)
            .is_some_and(|value| integer(value) != Some(code))
    }) {
        return None;
    }
    Some(code)
}

fn message_contains(response: &Value, hints: &[&str]) -> bool {
    ["msg", "message"].iter().any(|key| {
        response[*key]
            .as_str()
            .is_some_and(|message| hints.iter().any(|hint| message.contains(hint)))
    })
}

fn requires_review(response: &Value) -> bool {
    message_contains(
        response,
        &[
            "defaultBBR",
            "限购",
            "未支付",
            "重复下单",
            "人机",
            "验证码",
            "请验证",
            "风控",
            "登录",
        ],
    )
}

fn order_id(response: &Value) -> Option<String> {
    let fields = ["orderId", "order_id"];
    let data = &response["data"];
    let id = string(first(data, &fields));
    if fields
        .iter()
        .any(|key| data.get(key).is_some_and(|value| string(value) != id))
    {
        return None;
    }
    (id.bytes().all(|b| b.is_ascii_digit()) && id.bytes().any(|b| b != b'0')).then_some(id)
}

pub fn created_order(response: &Value) -> Option<String> {
    if order_code(response) != Some(0) || response["success"] == false || requires_review(response)
    {
        return None;
    }
    order_id(response)
}

fn order_detail_url(id: &str) -> String {
    format!("{SHOW}/platform/orderDetail.html?order_id={id}")
}

#[derive(Debug, PartialEq, Eq)]
enum OrderAction {
    Terminal(i64, String),
    Unpaid(String),
    Unknown(String),
}

fn trim_detail(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= 120 {
        trimmed.to_string()
    } else {
        format!("{}…", trimmed.chars().take(120).collect::<String>())
    }
}

fn unknown_response_detail(response: &Value) -> String {
    let mut parts = Vec::new();
    let errno = response.get("errno").and_then(integer);
    let code_val = response.get("code").and_then(integer);
    match (errno, code_val) {
        (Some(e), Some(c)) if e == c => parts.push(format!("code={e}")),
        (Some(e), Some(c)) => {
            parts.push(format!("errno={e}"));
            parts.push(format!("code={c}"));
        }
        (Some(e), None) => parts.push(format!("errno={e}")),
        (None, Some(c)) => parts.push(format!("code={c}")),
        (None, None) => {}
    }
    if let Some(success) = response.get("success").and_then(|v| v.as_bool()) {
        parts.push(format!("success={success}"));
    }
    let msg = trim_detail(&string(&response["msg"]));
    let message = trim_detail(&string(&response["message"]));
    if !msg.is_empty() {
        parts.push(format!("msg={msg}"));
    }
    if !message.is_empty() && message != msg {
        parts.push(format!("message={message}"));
    }
    parts.join(", ")
}

impl OrderAction {
    fn finish(self, guard: &mut SubmissionGuard, page: &str) -> Result<Outcome, String> {
        Ok(match self {
            Self::Terminal(code, message) => {
                guard.confirmed()?;
                Outcome::action(message, terminal_action_url(code, page).into())
            }
            Self::Unpaid(id) => Outcome::action(
                "已有未支付订单，请前往订单详情核对并处理，再手动确认已核对",
                order_detail_url(&id),
            ),
            Self::Unknown(detail) => {
                let text = if detail.is_empty() {
                    CHECK_ORDER.into()
                } else {
                    format!("{CHECK_ORDER}（接口返回：{detail}）")
                };
                Outcome::action(text, ORDERS.into())
            }
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Submission {
    Created(String),
    Rejected(String, bool),
    Stop(OrderAction),
}

fn submission_result(result: Result<Value, String>) -> Submission {
    let response = match result {
        Ok(response) => response,
        Err(error) => return Submission::Stop(OrderAction::Unknown(trim_detail(&error))),
    };
    if message_contains(&response, &["defaultBBR"]) {
        return Submission::Stop(OrderAction::Unknown(unknown_response_detail(&response)));
    }
    if let Some(id) = created_order(&response) {
        return Submission::Created(id);
    }
    if response.get("success").is_some_and(|value| value != &false) {
        return Submission::Stop(OrderAction::Unknown(unknown_response_detail(&response)));
    }
    let code = order_code(&response);
    if !first(&response["data"], &["orderId", "order_id"]).is_null() {
        return match (code, order_id(&response)) {
            (Some(100048), Some(id)) => Submission::Stop(OrderAction::Unpaid(id)),
            _ => Submission::Stop(OrderAction::Unknown(unknown_response_detail(&response))),
        };
    }
    match code {
        Some(100009) if !requires_review(&response) => Submission::Rejected("库存不足".into(), false),
        Some(100051) if !requires_review(&response) => {
            Submission::Rejected(message(&response), true)
        }
        Some(3 | 221 | 100041 | 900001 | 900002) if !requires_review(&response) => {
            Submission::Rejected(message(&response), false)
        }
        Some(code) if is_terminal(code) => {
            Submission::Stop(OrderAction::Terminal(code, message(&response)))
        }
        _ => Submission::Stop(OrderAction::Unknown(unknown_response_detail(&response))),
    }
}

fn terminal_action_url(code: i64, page: &str) -> &str {
    if matches!(code, 100003 | 100048 | 100079) {
        ORDERS
    } else {
        page
    }
}

pub async fn run(context: &TaskContext, guard: SubmissionGuard) -> Result<Outcome, String> {
    run_inner(context, guard, false).await
}

pub async fn run_without_preflight(
    context: &TaskContext,
    guard: SubmissionGuard,
) -> Result<Outcome, String> {
    run_inner(context, guard, true).await
}

async fn run_inner(
    context: &TaskContext,
    mut guard: SubmissionGuard,
    skip_preflight: bool,
) -> Result<Outcome, String> {
    let config: Config =
        serde_json::from_value(context.request.config.clone()).map_err(|_| "任务参数无效")?;
    let client = http::client(&config.account, SHOW)?;
    let order_client = http::order_client(&config.account, SHOW)?;
    let page = format!(
        "{MALL}/neul-next/ticket-renovation/detail.html?id={}",
        config.project_id
    );
    if !skip_preflight {
        let mut ready_detail = None;
        for check in 1..=context.request.max_attempts {
            context.report("running", "正在复核可售状态、票档价格与限购信息", check, None);
            let detail = if config.date.is_empty() {
                project(&client, config.project_id).await?
            } else {
                screens(&client, config.project_id, &config.date).await?
            };
            let (screen, ticket) =
                selected_ticket(&detail, &config).ok_or("所选场次或票档已变化，请重新加载商品")?;
            if unavailable(screen) || unavailable(ticket) {
                let waiting = (!unavailable(screen) || not_started(screen))
                    && (!unavailable(ticket) || not_started(ticket));
                if waiting && check < context.request.max_attempts {
                    context.report("running", "尚未开售，等待接口状态更新后重试", check, None);
                    context.pause(context.request.interval_ms).await;
                    continue;
                }
                let label = if unavailable(screen) && !not_started(screen) {
                    "场次"
                } else if unavailable(ticket) && !not_started(ticket) {
                    "票档"
                } else if unavailable(screen) {
                    "场次"
                } else {
                    "票档"
                };
                let reason = if waiting {
                    format!("所选{label}仍未开售，请确认开售时间或稍后重试")
                } else {
                    format!("所选{label}当前不可购买，请重新加载商品确认状态")
                };
                return Ok(Outcome::action(reason, page));
            }
            ready_detail = Some(detail);
            break;
        }
        let detail = ready_detail.ok_or("所选场次或票档仍未开售，请稍后重试")?;
        let (screen, ticket) =
            selected_ticket(&detail, &config).ok_or("所选场次或票档已变化，请重新加载商品")?;
        if ticket_price(screen, ticket) != config.unit_price {
            return Ok(Outcome::action(
                "票价或配送费已变化，请重新加载票档并确认价格",
                page,
            ));
        }
        let limit = number(&first(ticket, &["static_limit", "staticLimit"])["num"]);
        if limit > 0 && i64::from(config.count) > limit {
            return Err(format!("当前票档限购 {limit} 张"));
        }
        if first(screen, &["is_seat", "isSeat"]) == true
            || number(first(screen, &["is_seat", "isSeat"])) == 1
        {
            return Ok(Outcome::action(
                "该场次需要选座，请在官方页面完成购票",
                page,
            ));
        }
    }
    let csrf = http::cookie_value(&config.account.cookie, "bili_jct");
    let mut prepared = Value::Null;
    let mut session_user_agent = String::new();
    let mut last_error = String::new();
    for attempt in 1..=context.request.max_attempts {
        if prepared["token"].as_str().unwrap_or_default().is_empty() {
            context.report("running", "正在准备订单", attempt, None);
            session_user_agent = http::user_agent();
            let credentials = context.credentials_with_user_agent(&session_user_agent).await?;
            let response = http::json_with_user_agent(client.post(format!("{SHOW}/api/ticket/order/prepare"))
                .query(&[("project_id", config.project_id)])
                .json(&json!({
                    "project_id": config.project_id, "screen_id": config.screen_id, "sku_id": config.sku_id,
                    "count": config.count, "order_type": 1, "buyer_info": config.buyers,
                    "ticket_agent": "", "newRisk": true,
                    "requestSource": "neul-next", "token": credentials["ctoken"], "csrf": csrf,
                })), &session_user_agent).await?;
            if order_code(&response) == Some(0)
                && response["success"] != false
                && !requires_review(&response)
                && !string(&response["data"]["token"]).is_empty()
            {
                prepared = response["data"].clone();
            } else {
                last_error = message(&response);
                if is_terminal(code(&response)) || requires_review(&response) {
                    return Ok(Outcome::action(last_error, page));
                }
            }
        }
        if !prepared.is_null() {
            if session_user_agent.is_empty() {
                session_user_agent = http::user_agent();
            }
            let credentials = context.credentials_with_user_agent(&session_user_agent).await?;
            let ptoken = string(&prepared["ptoken"]).replace('=', "");
            let device_id = format!(
                "{:x}",
                md5::compute(format!(
                    "{}{}",
                    http::cookie_value(&config.account.cookie, "buvid3"),
                    session_user_agent
                ))
            );
            context.report("running", "正在提交订单", attempt, None);
            let request = order_client.post(format!("{SHOW}/api/ticket/order/createV2"))
                .query(&[("project_id", config.project_id.to_string()), ("ptoken", ptoken.clone())])
                .json(&json!({
                    "project_id": config.project_id, "screen_id": config.screen_id, "sku_id": config.sku_id,
                    "count": config.count, "pay_money": config.unit_price * i64::from(config.count), "order_type": 1,
                    "buyer_info": serde_json::to_string(&config.buyers).map_err(|_| "观演人信息无效")?,
                    "buyer": config.buyer, "tel": config.tel, "deliver_info": config.deliver_info.to_string(),
                    "token": prepared["token"], "ptoken": ptoken, "ctoken": credentials["ctoken"],
                    "timestamp": clock::now_ms() + context.request.offset_ms, "device_id": device_id,
                    "again": 1, "newRisk": true, "requestSource": "neul-next", "csrf": csrf,
                    "orderCreateUrl": format!("{SHOW}/api/ticket/order/createV2"),
                }));
            let response = guard.start(|| http::json_with_user_agent(request, &session_user_agent))?;
            match submission_result(response.await) {
                Submission::Created(order_id) => {
                    let url = order_detail_url(&order_id);
                    context.report(
                        "running",
                        "订单已创建，正在确认支付入口",
                        attempt,
                        Some(url.clone()),
                    );
                    let cleanup = guard.confirmed();
                    let pay = http::json(
                        client
                            .get(format!("{SHOW}/api/ticket/order/getPayParam"))
                            .query(&[("order_id", &order_id)]),
                    )
                    .await;
                    let message = if pay.as_ref().is_ok_and(|r| code(r) == 0) {
                        "订单已创建，请前往会员购完成支付"
                    } else {
                        "订单已创建，支付信息暂不可用，请在官方订单详情中确认"
                    };
                    return Ok(Outcome {
                        status: "succeeded",
                        message: match cleanup {
                            Ok(()) => message.into(),
                            Err(error) => format!("{message}。{error}"),
                        },
                        order_url: Some(url),
                        ticket_found: false,
                    });
                }
                Submission::Stop(action) => return action.finish(&mut guard, &page),
                Submission::Rejected(reason, reset_prepared) => {
                    guard.confirmed()?;
                    if reset_prepared {
                        prepared = Value::Null;
                    }
                    last_error = reason;
                }
            }
            context.report(
                "running",
                format!("{last_error}；等待下一次尝试"),
                attempt,
                None,
            );
            if attempt < context.request.max_attempts {
                context.pause(context.request.interval_ms).await;
            }
        } else {
            context.report(
                "running",
                format!("{last_error}；等待重新准备订单"),
                attempt,
                None,
            );
            if attempt < context.request.max_attempts {
                context.pause(context.request.interval_ms).await;
            }
        }
    }
    Err(format!("已达到尝试次数上限：{last_error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn search_rejects_invalid_input_before_creating_a_client() {
        let account = Account {
            cookie: String::new(),
            proxy: String::new(),
            subscription_id: String::new(),
            subscription_node_id: String::new(),
        };
        assert_eq!(
            bili_search(account.clone(), " \n\t　".into(), 1).await,
            Err("请输入搜索关键词".into())
        );
        assert_eq!(
            bili_search(account, "上海".into(), 0).await,
            Err("搜索页码必须从 1 开始".into())
        );
    }

    #[test]
    fn success_requires_a_real_order_id() {
        assert_eq!(
            created_order(&json!({"errno":0,"data":{"orderId":123}})),
            Some("123".into())
        );
        assert_eq!(
            created_order(&json!({"code":"0","data":{"order_id":"123"}})),
            Some("123".into())
        );
        assert_eq!(
            created_order(&json!({"errno":0,"msg":"defaultBBR","data":{"orderId":123}})),
            None
        );
        assert_eq!(created_order(&json!({"errno":0,"data":{}})), None);
        assert_eq!(created_order(&json!({"data":{"orderId":123}})), None);
        assert!(is_terminal(100044));
        assert!(is_terminal(100048));
        assert!(!is_terminal(100051));
    }

    #[test]
    fn submission_only_releases_the_gate_for_recognized_results() {
        assert_eq!(
            submission_result(Err("mock timeout".into())),
            Submission::Stop(OrderAction::Unknown("mock timeout".into()))
        );
        for response in [
            json!({"code":42}),
            json!({"code":0,"data":{}}),
            json!({"code":0,"msg":"defaultBBR"}),
            json!({"code":0,"errno":100009}),
            json!({"code":100009,"msg":"请验证账号"}),
            json!({"code":100009,"data":{"order_id":1}}),
        ] {
            assert!(matches!(
                submission_result(Ok(response)),
                Submission::Stop(OrderAction::Unknown(_))
            ));
        }
        assert_eq!(
            submission_result(Ok(json!({"code":100009}))),
            Submission::Rejected("库存不足".into(), false)
        );
        assert!(matches!(
            submission_result(Ok(json!({
                "errno": 900001,
                "msg": "前方拥堵，请重试.",
                "data": {"orderId": null, "token": null}
            }))),
            Submission::Rejected(_, false)
        ));
        assert!(matches!(
            submission_result(Ok(json!({"errno": 100051, "msg": "token expired"}))),
            Submission::Rejected(_, true)
        ));
        assert!(matches!(
            submission_result(Ok(json!({"errno": 100041, "msg": "not started"}))),
            Submission::Rejected(_, false)
        ));
        assert!(matches!(
            submission_result(Ok(json!({"errno": 900001, "data": {"orderId": 1}}))),
            Submission::Stop(OrderAction::Unknown(_))
        ));
        assert!(matches!(
            submission_result(Ok(json!({"code":100044}))),
            Submission::Stop(OrderAction::Terminal(100044, _))
        ));
        assert_eq!(
            submission_result(Ok(json!({"code":0,"data":{"order_id":1}}))),
            Submission::Created("1".into())
        );
    }

    #[test]
    fn review_actions_keep_the_submission_pending() {
        let path =
            std::env::temp_dir().join(format!("tickets-bili-review-{}", uuid::Uuid::new_v4()));
        let unpaid_url = "https://show.bilibili.com/platform/orderDetail.html?order_id=123";
        for (response, url) in [
            (
                json!({"code":100009,"msg":"库存不足","message":"已有未支付订单"}),
                ORDERS,
            ),
            (
                json!({"code":100009,"msg":"请验证","message":"库存不足"}),
                ORDERS,
            ),
            (
                json!({"code":0,"msg":"OK","message":"重复下单","data":{"orderId":123}}),
                ORDERS,
            ),
            (json!({"errno":100048,"data":{"order_id":123}}), unpaid_url),
            (
                json!({"code":"100048","success":false,"msg":"已有未支付订单","data":{"orderId":"123","order_id":123}}),
                unpaid_url,
            ),
            (
                json!({"code":100048,"msg":"已创建","message":"defaultBBR","data":{"orderId":123}}),
                ORDERS,
            ),
            (
                json!({"code":100048,"success":true,"data":{"orderId":123}}),
                ORDERS,
            ),
            (
                json!({"code":100048,"errno":0,"data":{"orderId":123}}),
                ORDERS,
            ),
            (
                json!({"code":100048,"data":{"orderId":123,"order_id":456}}),
                ORDERS,
            ),
            (json!({"code":100048,"data":{"order_id":"000"}}), ORDERS),
        ] {
            let mut guard = SubmissionGuard::reserve(&path).unwrap();
            let response = guard.start(|| Ok(response)).unwrap();
            let Submission::Stop(action) = submission_result(response) else {
                panic!("expected a review action");
            };
            let outcome = action.finish(&mut guard, "project").unwrap();
            assert_eq!(outcome.status, "needs_action");
            assert_eq!(outcome.order_url.as_deref(), Some(url));
            if url == unpaid_url {
                assert!(outcome.message.contains("已有未支付订单"));
            } else {
                assert!(outcome.message.starts_with(CHECK_ORDER), "{}", outcome.message);
            }
            drop(guard);
            assert_eq!(
                SubmissionGuard::reserve(&path).err().as_deref(),
                Some(CHECK_ORDER)
            );
            let id = SubmissionGuard::pending_id(&path).unwrap().unwrap();
            SubmissionGuard::acknowledge(&path, &id).unwrap();
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn terminal_actions_link_to_the_project_or_existing_orders() {
        let page = "https://mall.bilibili.com/neul-next/ticket-renovation/detail.html?id=123";
        for (codes, expected) in [
            (
                &[100044, -352, 100034, -101, -111, 100016, 100017, 100039][..],
                page,
            ),
            (&[100003, 100048, 100079][..], ORDERS),
        ] {
            for &code in codes {
                let Submission::Stop(OrderAction::Terminal(actual_code, _)) =
                    submission_result(Ok(json!({"code":code})))
                else {
                    panic!("expected terminal action for {code}");
                };
                assert_eq!(terminal_action_url(actual_code, page), expected);
            }
        }
    }

    #[test]
    fn default_bbr_in_either_message_field_takes_precedence_over_order_codes() {
        for code in [
            0, 100009, -101, -111, -352, 100044, 100003, 100048, 100079, 100034, 100016, 100017,
            100039, 42,
        ] {
            for messages in [
                json!({"msg":"defaultBBR","message":"其他信息"}),
                json!({"msg":"库存不足","message":"响应包含 defaultBBR，请核对"}),
                json!({"message":"defaultBBR"}),
                json!({"msg":null,"message":"defaultBBR"}),
            ] {
                for code_field in ["code", "errno"] {
                    let mut response = messages.clone();
                    response[code_field] = json!(code);
                    assert!(requires_review(&response), "{response}");
                    assert!(
                        matches!(
                            submission_result(Ok(response.clone())),
                            Submission::Stop(OrderAction::Unknown(_))
                        ),
                        "{response}"
                    );
                }
            }
        }

        let response = json!({
            "code": 0, "success": true, "msg": "ok", "message": "defaultBBR",
            "data": {"order_id": 42}
        });
        assert_eq!(created_order(&response), None);
        assert_eq!(
            submission_result(Ok(response)),
            Submission::Stop(OrderAction::Unknown(
                "code=0, success=true, msg=ok, message=defaultBBR".into()
            ))
        );
    }

    #[test]
    fn price_includes_delivery_and_supports_both_api_shapes() {
        assert_eq!(
            ticket_price(&json!({"expressFee":1200}), &json!({"ticketPrice":8800})),
            10000
        );
        assert_eq!(
            ticket_price(&json!({"express_fee":0}), &json!({"price":8800})),
            8800
        );
    }

    #[test]
    fn availability_honors_explicit_flags_before_sale_status() {
        for key in ["clickable", "canClick"] {
            for value in [json!(false), json!(0), json!("0"), json!("false")] {
                assert!(unavailable(&json!({ key: value, "saleFlagNumber": 2 })));
            }
            for value in [json!(true), json!(1), json!("1"), json!("true")] {
                assert!(!unavailable(&json!({ key: value, "saleFlagNumber": 101 })));
            }
        }
        assert!(unavailable(&json!({ "sale_flag_number": 4 })));
        assert!(unavailable(&json!({ "saleFlag": { "number": 105 } })));
        assert!(!unavailable(&json!({ "saleFlagNumber": 6 })));
        assert!(!unavailable(&json!({})));
        assert!(not_started(&json!({ "clickable": false, "saleFlag": { "number": 1 } })));
        assert!(not_started(&json!({ "sale_flag_number": 101 })));
        assert!(!not_started(&json!({ "clickable": true, "saleFlagNumber": 101 })));
        assert!(!not_started(&json!({ "clickable": false, "saleFlagNumber": 3 })));
        assert!(!not_started(&json!({ "clickable": false, "saleFlagNumber": 4 })));
    }

    #[test]
    fn detail_accepts_the_new_success_envelope_but_orders_require_a_code() {
        assert!(project_data(json!({ "success": true, "data": { "screenList": [] } })).is_ok());
        assert!(project_data(json!({ "success": false, "code": 0, "data": {} })).is_err());
        assert!(data(json!({ "success": true, "data": {} })).is_err());
    }

    #[test]
    fn info_by_date_distinguishes_null_data_from_errors() {
        assert_eq!(
            info_by_date_data(json!({"errno": 0, "code": 0, "msg": "", "data": null})),
            Ok(None)
        );
        assert_eq!(
            info_by_date_data(json!({"errno": 0, "data": {"screen_list": []}})),
            Ok(Some(json!({"screen_list": []})))
        );
        assert!(info_by_date_data(json!({"errno": -101, "data": null})).is_err());
        assert!(info_by_date_data(json!({"errno": 0, "success": false, "data": null})).is_err());
        assert_eq!(
            info_by_date_data(json!({"errno": 0, "data": []})),
            Err("接口未返回有效数据".into())
        );
    }

    #[test]
    fn project_fallback_filters_screens_by_event_date() {
        let detail = json!({
            "screenList": [
                {
                    "id": 1045642,
                    "start_time": 1798250400,
                    "start_time_str": "2026-12-26",
                    "name": " 2026-12-26",
                    "show_date": "2026-12-23"
                },
                {
                    "id": 1045643,
                    "start_time": 1798336800,
                    "start_time_str": "2026-12-27",
                    "name": "2026-12-27",
                    "show_date": "2026-12-23"
                },
                {
                    "id": 1045644,
                    "start_time": 1798214400,
                    "name": "跨零点场次"
                }
            ]
        });
        let matched = screens_from_project(&detail, "2026-12-26").unwrap();
        let ids: Vec<i64> = matched["screen_list"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| number(&s["id"]))
            .collect();
        assert_eq!(ids, vec![1045642, 1045644]);
        assert!(screens_from_project(&detail, "2026-12-23").is_err());
        assert!(screens_from_project(&detail, "2026-12-2").is_err());
        assert!(screens_from_project(&json!({}), "2026-12-26").is_err());
    }
}
