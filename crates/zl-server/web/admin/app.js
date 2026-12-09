"use strict";

const ACCOUNT_LABELS = {
  SignedOut: ["Chưa đăng nhập", "warn"],
  Connecting: ["Đang kiểm tra phiên…", "warn"],
  Online: ["Đã đăng nhập", "ok"],
  SessionExpired: ["Phiên hết hạn, cần quét QR lại", "bad"],
};

function $(id) { return document.getElementById(id); }
function show(el, on) { el.hidden = !on; }

function fmtDuration(s) {
  const d = Math.floor(s / 86400), h = Math.floor(s % 86400 / 3600), m = Math.floor(s % 3600 / 60);
  return (d ? d + " ngày " : "") + (d || h ? h + " giờ " : "") + m + " phút";
}

function temp(el, value, warnAt, badAt) {
  if (value == null) { el.textContent = "—"; el.className = ""; return; }
  el.textContent = value.toFixed(1) + " °C";
  el.className = value >= badAt ? "bad" : value >= warnAt ? "warn" : "ok";
}

// -- status page ---------------------------------------------------------------------------

function renderStatus(s) {
  $("version").textContent = s.version;
  $("uptime").textContent = fmtDuration(s.uptime_s);

  const sys = s.system;
  temp($("cpu"), sys.cpu_temp_c, 75, 90);
  const bat = $("battery");
  if (sys.battery_percent != null) {
    temp(bat, sys.battery_temp_c, 40, 45);
    bat.textContent = sys.battery_percent + "% · " + (sys.battery_status || "") +
      (sys.battery_temp_c != null ? " · " + sys.battery_temp_c.toFixed(1) + " °C" : "");
  }
  if (sys.mem_available_mb != null)
    $("mem").textContent = (sys.mem_available_mb / 1024).toFixed(1) + " / " + (sys.mem_total_mb / 1024).toFixed(1) + " GB";
  if (sys.disk_free_gb != null)
    $("disk").textContent = sys.disk_free_gb.toFixed(0) + " / " + sys.disk_total_gb.toFixed(0) + " GB";

  renderStore(s.store, s.settings);
  $("updated").textContent = "Cập nhật lúc " + new Date().toLocaleTimeString("vi-VN");
  renderAccount(s.account);
}

async function refresh() {
  try {
    const r = await fetch("/admin/api/status", { cache: "no-store" });
    if (!r.ok) throw new Error("HTTP " + r.status);
    renderStatus(await r.json());
  } catch (e) {
    $("updated").textContent = "Mất kết nối tới server (" + e.message + ")";
  }
}

const NET_LABELS = { yes: "4G / mạng tính phí", no: "Wi-Fi", unknown: "không rõ" };

function fmtBytes(n) {
  if (n >= 1 << 30) return (n / (1 << 30)).toFixed(1) + " GB";
  if (n >= 1 << 20) return (n / (1 << 20)).toFixed(1) + " MB";
  return Math.round(n / 1024) + " KB";
}

function renderStore(store, settings) {
  const nf = new Intl.NumberFormat("vi-VN");
  $("st-messages").textContent = nf.format(store.messages);
  $("st-threads").textContent = nf.format(store.threads);
  $("st-frames").textContent = nf.format(store.raw_frames);
  const count = (pred) => store.media.filter(pred).reduce((a, m) => a + m[2], 0);
  const ready = count((m) => m[1] === "Ready");
  const waiting = count((m) => m[1] === "WaitingForWifi");
  const pending = count((m) => m[1] === "Pending");
  const lost = count((m) => m[1] === "Expired" || m[1] === "Failed");
  $("st-media").textContent = nf.format(ready) + " đã tải (" + fmtBytes(store.media_bytes) + ")" +
    (pending ? " · " + pending + " đang chờ" : "") +
    (waiting ? " · " + waiting + " chờ Wi-Fi" : "") +
    (lost ? " · " + lost + " hết hạn/lỗi" : "");
  renderSettings(settings);
}

function renderSettings(s) {
  const net = NET_LABELS[s.metered] || s.metered;
  $("st-network").textContent = net + (s.thumbs_only ? " · chỉ tải thumbnail" : " · tải cả bản gốc");
  $("st-network").className = s.thumbs_only ? "warn" : "ok";
  for (const r of document.querySelectorAll("input[name=media_mode]")) r.checked = r.value === s.media_mode;
  $("settings-net").textContent = "Mạng hiện tại: " + net + ". " +
    (s.thumbs_only ? "Bản gốc đang được hoãn." : "Bản gốc đang được tải.");
}

async function saveSettings(ev) {
  const r = await fetch("/admin/api/settings", {
    method: "POST",
    headers: { "X-ZL-Admin": "1", "Content-Type": "application/json" },
    body: JSON.stringify({ media_mode: ev.target.value }),
  });
  if (r.ok) renderSettings(await r.json());
  else alert(await r.text());
}

// -- Zalo account --------------------------------------------------------------------------

let qrCountdown = null;

function renderAccount(a) {
  const [label, cls] = ACCOUNT_LABELS[a.state] || [a.state, ""];
  $("account").textContent = a.display_name && a.state === "Online" ? label + ": " + a.display_name : label;
  $("account").className = "big " + cls;

  const online = a.state === "Online" || a.state === "Connecting";
  show($("zalo-account"), online);
  show($("zalo-login"), !online);
  if (online) {
    $("zalo-name").textContent = a.display_name || "Tài khoản Zalo";
    $("zalo-uin").textContent = a.uin ? "ID: " + a.uin : "";
    $("zalo-state").textContent = label;
    $("zalo-state").className = cls;
    const av = $("zalo-avatar");
    if (a.avatar) { av.src = a.avatar; show(av, true); } else show(av, false);
  }
  renderQr(a.qr, a.state);
}

function renderQr(qr, state) {
  clearInterval(qrCountdown);
  const img = $("qr-img"), text = $("qr-text"), err = $("zalo-error");
  const busy = qr.phase === "Requesting" || qr.phase === "Waiting" || qr.phase === "Scanned";
  show(img, qr.phase === "Waiting");
  show($("btn-qr"), !busy);
  show($("btn-qr-cancel"), busy);
  show(err, qr.phase === "Failed");
  text.className = "muted";

  switch (qr.phase) {
    case "Idle":
      text.textContent = state === "SessionExpired"
        ? "Zalo đã từ chối phiên cũ. Hãy tạo mã QR mới để đăng nhập lại."
        : "Server chưa đăng nhập Zalo.";
      $("btn-qr").textContent = "Tạo mã QR";
      break;
    case "Requesting":
      text.textContent = "Đang xin mã QR từ Zalo…";
      break;
    case "Waiting": {
      img.src = qr.image;
      let left = qr.expires_in_s;
      const tick = () => {
        text.textContent = "Mã hết hạn sau " + left + " giây" + (qr.ticket > 1 ? " (mã thứ " + qr.ticket + ")" : "");
        if (left > 0) left--;
      };
      tick();
      qrCountdown = setInterval(tick, 1000);
      break;
    }
    case "Scanned":
      text.textContent = "Đã quét bởi " + qr.name + ". Hãy bấm Đăng nhập trên điện thoại…";
      text.className = "ok";
      break;
    case "Failed":
      text.textContent = "Chưa đăng nhập.";
      err.textContent = qr.message + (qr.retry_after_s ? " (thử lại sau " + qr.retry_after_s + " giây)" : "");
      $("btn-qr").textContent = "Thử lại";
      break;
  }
}

async function action(path, confirmText) {
  if (confirmText && !confirm(confirmText)) return;
  try {
    const r = await fetch(path, { method: "POST", headers: { "X-ZL-Admin": "1" } });
    if (!r.ok) throw new Error(await r.text() || "HTTP " + r.status);
  } catch (e) {
    const err = $("zalo-error");
    err.textContent = e.message;
    show(err, true);
  }
}

function listenEvents() {
  const es = new EventSource("/admin/api/events");
  es.addEventListener("account", (ev) => renderAccount(JSON.parse(ev.data)));
  // EventSource reconnects by itself; refresh the rest of the page when it comes back.
  es.addEventListener("open", refresh);
}

// -- devices -----------------------------------------------------------------------------

function fmtTime(ms) {
  return ms ? new Date(ms).toLocaleString("vi-VN") : "chưa kết nối";
}

async function loadDevices() {
  const list = $("device-list");
  try {
    const r = await fetch("/admin/api/devices", { cache: "no-store" });
    if (!r.ok) throw new Error("HTTP " + r.status);
    const devices = await r.json();
    list.replaceChildren();
    if (!devices.length) {
      const li = document.createElement("li");
      li.className = "muted";
      li.textContent = "Chưa có thiết bị nào.";
      list.append(li);
    }
    for (const d of devices) {
      const li = document.createElement("li");
      const info = document.createElement("div");
      const name = document.createElement("b");
      name.textContent = d.name;
      const meta = document.createElement("div");
      meta.className = "muted";
      meta.textContent = "Tạo: " + fmtTime(d.created_ms) + " · Lần cuối: " + fmtTime(d.last_seen_ms);
      info.append(name, meta);
      const btn = document.createElement("button");
      btn.className = "secondary";
      btn.textContent = "Thu hồi";
      btn.addEventListener("click", async () => {
        if (!confirm("Thu hồi \"" + d.name + "\"? Thiết bị này sẽ không kết nối được nữa.")) return;
        await fetch("/admin/api/devices/" + d.id + "/revoke", { method: "POST", headers: { "X-ZL-Admin": "1" } });
        loadDevices();
      });
      li.append(info, btn);
      list.append(li);
    }
  } catch (e) {
    list.textContent = "Không tải được danh sách: " + e.message;
  }
}

async function createDevice(ev) {
  ev.preventDefault();
  const name = $("device-name").value.trim();
  if (!name) return;
  const r = await fetch("/admin/api/devices", {
    method: "POST",
    headers: { "X-ZL-Admin": "1", "Content-Type": "application/json" },
    body: JSON.stringify({ name }),
  });
  if (!r.ok) { alert(await r.text()); return; }
  const created = await r.json();
  $("device-token").textContent = created.token;
  show($("device-token-box"), true);
  $("device-name").value = "";
  loadDevices();
}

// -- navigation ----------------------------------------------------------------------------

function route() {
  const id = (location.hash || "#status").slice(1);
  for (const sec of document.querySelectorAll("main > section")) sec.hidden = sec.id !== id;
  for (const a of document.querySelectorAll("nav a")) a.classList.toggle("active", a.hash === "#" + id);
  if (id === "devices") loadDevices();
  else show($("device-token-box"), false);
}

window.addEventListener("hashchange", route);
document.addEventListener("DOMContentLoaded", () => {
  $("device-form").addEventListener("submit", createDevice);
  for (const r of document.querySelectorAll("input[name=media_mode]")) r.addEventListener("change", saveSettings);
  route();
  $("btn-qr").addEventListener("click", () => action("/admin/api/zalo/qr"));
  $("btn-qr-cancel").addEventListener("click", () => action("/admin/api/zalo/qr/cancel"));
  $("pw-form").addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const err = $("zalo-error");
    show(err, false);
    try {
      const r = await fetch("/admin/api/zalo/password", {
        method: "POST",
        headers: { "X-ZL-Admin": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ phone: $("pw-phone").value, password: $("pw-pass").value }),
      });
      $("pw-pass").value = "";
      if (!r.ok) throw new Error(await r.text() || "HTTP " + r.status);
    } catch (e) {
      err.textContent = e.message;
      show(err, true);
    }
  });
  $("btn-logout").addEventListener("click", () => action("/admin/api/zalo/logout",
    "Đăng xuất Zalo khỏi server? Server sẽ ngừng nhận tin cho tới khi quét QR lại."));
  refresh();
  listenEvents();
  setInterval(refresh, 10000);
});
