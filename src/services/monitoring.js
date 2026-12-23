import { timestamp } from "./platforms.js";

export function restoreMonitorForm(saved = {}, clock = null) {
    return {
        intervalSeconds: 60, maxChecks: 0, scheduled: false, startAt: "", hasEnd: false, endAt: "",
        ...saved,
        offsetMs: clock?.offsetMs ?? saved?.offsetMs ?? 0,
    };
}

export function normalizeWechat(value = {}) {
    const legacy = value != null && Object.hasOwn(value, "executable");
    return {
        enabled: value?.enabled === true,
        target: legacy ? "" : String(value?.target || "").trim(),
        accountId: legacy ? "" : String(value?.accountId || "").trim(),
    };
}

export function wechatProblem(value) {
    const config = normalizeWechat(value);
    if (!config.enabled) return "";
    if (!config.accountId || /[\s\x00-\x1f\x7f]/.test(config.accountId) || config.accountId.length > 256) return "请在设置中扫码绑定微信";
    if (!/^[^\s@]+@im\.wechat$/.test(config.target) || /[\x00-\x1f\x7f]/.test(config.target) || config.target.length > 256) return "请先在微信中向 Bot 发一条消息，建立通知会话";
    return "";
}

export function monitorOptions(form, wechat, now = Date.now()) {
    if (!Number.isInteger(form.intervalSeconds) || form.intervalSeconds < 5 || form.intervalSeconds > 3600) throw new Error("查询间隔须为 5–3600 秒的整数");
    if (!Number.isInteger(form.maxChecks) || form.maxChecks < 0 || form.maxChecks > 100000) throw new Error("查询次数须为 0–100000 的整数，0 表示不限次数");
    if (!Number.isInteger(form.offsetMs) || Math.abs(form.offsetMs) > 86400000) throw new Error("修正时间须为 ±86400000 毫秒内的整数");
    const startAt = form.scheduled ? timestamp(form.startAt) : 0;
    const endAt = form.hasEnd ? timestamp(form.endAt) : 0;
    if (form.scheduled && !startAt) throw new Error("请选择有效的监控开始时间");
    if (form.hasEnd && (!endAt || endAt <= Math.max(startAt, now + form.offsetMs))) throw new Error("结束时间必须晚于开始时间和当前时间");
    const config = normalizeWechat(wechat);
    // 提交任务时从后端获取当前绑定，页面缓存中的接收会话可能已经过期。
    return { startAt, endAt, intervalMs: form.intervalSeconds * 1000, maxAttempts: form.maxChecks, offsetMs: form.offsetMs, wechat: config };
}

export function validateAutoPurchase({ project, screen, ticket, count, buyers, buyer, tel, address, maxAttempts = 5, intervalMs = 1000 }) {
    if (!project || !screen || !ticket) return "请先选择场次和票档";
    if (screen.requiresSeat) return "该场次需要选座，仅支持余票提醒，无法自动下单";
    if (!Number.isFinite(Number(ticket.price)) || Number(ticket.price) <= 0) return "票价无效，请重新加载活动";
    if (!Number.isInteger(count) || count < 1 || count > Math.min(ticket.limit || 20, 20)) return "购买数量超出票档限购范围";
    if (buyers.length !== count) return "请选择与购买张数一致的观演人";
    if (new Set(buyers).size !== buyers.length) return "请勿重复选择同一观演人";
    if (!buyer?.trim() || !/^\+?\d{6,20}$/.test(tel || "")) return "请填写联系人姓名和有效电话";
    if ((project.requiresDelivery || screen.deliveryFee > 0) && !address) return "该票档需要配送，请选择收货地址";
    if (!Number.isInteger(maxAttempts) || maxAttempts < 1 || maxAttempts > 100) return "下单尝试次数必须在 1–100 之间";
    if (!Number.isInteger(intervalMs) || intervalMs < 300 || intervalMs > 60000) return "下单重试间隔必须在 300–60000 毫秒之间";
    return "";
}

export function selectedMonitorRequest({ platform, project, screen, ticket, account, date = "", options, purchase = null }, createId = () => crypto.randomUUID()) {
    const selectedScreen = project?.screens?.find(item => String(item.id) === String(screen?.id));
    const selectedTicket = selectedScreen?.tickets?.find(item => String(item.id) === String(ticket?.id));
    if (!project?.id || !selectedScreen?.id || !selectedTicket?.id) {
        throw new Error("请先选择要监控的场次和一个票档");
    }
    const { endAt, wechat, ...timing } = options;
    return {
        id: `${platform}-${createId()}`, mode: "monitor", platform,
        title: `${project.name} · ${selectedScreen.name} · ${selectedTicket.name}`,
        ...timing,
        config: {
            account: { ...account }, projectId: String(project.id), screenId: String(selectedScreen.id),
            skuId: String(selectedTicket.id), date, endAt, wechat,
            ...(purchase ? { purchase } : {}),
        },
    };
}
