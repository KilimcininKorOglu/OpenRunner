/** The texts of the page in each language, and dates and durations. */

export const TEXTS = {
  en: {
    "menu.status": "Status",
    "menu.jobs": "Jobs",
    "menu.system": "System",
    "menu.open": "Open the menu",
    "menu.label": "Main menu",
    "login.title": "Sign in to OpenRunner",
    "login.user": "Username",
    "login.password": "Password",
    "login.submit": "Sign in",
    "login.busy": "Signing in…",
    "login.cookie":
      "The browser did not keep the session. Safari does this when the address is not HTTPS. Use Chrome or Firefox, or open the HTTPS address.",
    "logout": "Sign out",
    "language": "Language",
    "theme": "Theme",
    "theme.system": "System",
    "theme.light": "Light",
    "theme.dark": "Dark",
    "error.offline": "The server cannot be reached. The page tries again.",
    "error.wrong_login": "The username or the password is wrong.",
    "error.timeout": "The server took too long to answer.",
    "error.not_found": "This page does not exist.",
    "error.not_running": "This job is not running any more.",
    "error.no_restart": "The service cannot restart itself.",
    "error.cannot_start":
      "The service was not restarted, because it could not start with its config file. Its log has the reason.",
    "error.setting": "Setting: {setting}.",
    "error.other": "The server had an error ({code}). Its log has the details.",
    "status.machine": "Machine",
    "status.version": "Version",
    "status.system": "System",
    "status.started": "Running since",
    "status.registrations": "Registrations",
    "status.none": "There is no registration. Add one with 'openrunner configure'.",
    "status.recent": "Latest jobs",
    "status.all": "All jobs",
    "status.idle": "Idle",
    "status.job": "Runs a job",
    "link.connected": "Connected",
    "link.disconnected": "Not connected",
    "link.reconnecting": "Reconnecting",
    "link.ended": "Ended",
    "link.failed": "Failed; the log of the service has the reason",
    "jobs.none": "No job has run yet.",
    "jobs.pages": "Pages",
    "jobs.page": "Page {page} of {pages}",
    "jobs.newer": "Newer",
    "jobs.older": "Older",
    "job.missing": "This job is not in the history. Old jobs are removed.",
    "job.unreadable": "The record of this job cannot be read.",
    "job.github": "Open the run on GitHub",
    "job.cancel": "Cancel job",
    "job.cancel.question": "Cancel this job? GitHub shows it as cancelled then.",
    "job.cancelling": "Cancelling…",
    "job.steps": "Steps",
    "job.errors": "Errors of the job",
    "job.registration": "Registration",
    "job.repository": "Repository",
    "job.workflow": "Workflow",
    "job.event": "Event",
    "job.ref": "Branch or tag",
    "job.commit": "Commit",
    "job.started": "Started",
    "job.duration": "Duration",
    "job.attempt": "Attempt",
    "state.running": "Running",
    "state.success": "Succeeded",
    "state.failure": "Failed",
    "state.cancelled": "Cancelled",
    "state.skipped": "Skipped",
    "state.abandoned": "Lost its connection to GitHub",
    "state.cut": "Interrupted",
    "state.unreadable": "Unreadable",
    "state.pending": "Waiting",
    "restart": "Restart",
    "restart.title": "Restart the service",
    "restart.about":
      "The service takes no new job, waits for the running jobs and then restarts. You must sign in again after that.",
    "restart.question": "Restart the service? The restart cannot be stopped once it waits.",
    "restart.busy": "It waits for the jobs of these registrations, with no time limit: {names}.",
    "restart.waiting":
      "The service restarts when no job runs any more. It takes no new job until then.",
    "restart.impossible":
      "The service was not started through its installed link, so it cannot restart itself. Restart it on the server.",
    "ask.back": "Go back",
    "log.times": "Show times",
    "log.empty": "This step has no log.",
    "log.waiting": "Waiting for output…",
    "log.more": "Show more lines",
    "log.summary": "Summary",
    "time.h": "h",
    "time.m": "m",
    "time.s": "s",
  },
  tr: {
    "menu.status": "Durum",
    "menu.jobs": "İşler",
    "menu.system": "Sistem",
    "menu.open": "Menüyü aç",
    "menu.label": "Ana menü",
    "login.title": "OpenRunner'a giriş yap",
    "login.user": "Kullanıcı adı",
    "login.password": "Şifre",
    "login.submit": "Giriş yap",
    "login.busy": "Giriş yapılıyor…",
    "login.cookie":
      "Tarayıcınız oturumu saklamadı. Safari, HTTPS olmayan adreslerde böyle davranır. Chrome veya Firefox kullanın ya da HTTPS adresini açın.",
    "logout": "Çıkış yap",
    "language": "Dil",
    "theme": "Tema",
    "theme.system": "Sistem",
    "theme.light": "Açık",
    "theme.dark": "Koyu",
    "error.offline": "Sunucuya ulaşılamıyor. Sayfa yeniden deniyor.",
    "error.wrong_login": "Kullanıcı adı veya şifre yanlış.",
    "error.timeout": "Sunucu zamanında cevap vermedi.",
    "error.not_found": "Bu sayfa bulunamadı.",
    "error.not_running": "Bu iş artık çalışmıyor.",
    "error.no_restart": "Servis kendini yeniden başlatamaz.",
    "error.cannot_start":
      "Servis yeniden başlatılmadı, çünkü config dosyasıyla başlayamaz. Nedeni servisin log'unda yazar.",
    "error.setting": "Ayar: {setting}.",
    "error.other": "Sunucuda bir hata oluştu ({code}). Ayrıntılar servisin log'unda yazar.",
    "status.machine": "Makine",
    "status.version": "Sürüm",
    "status.system": "Sistem",
    "status.started": "Çalışmaya başladı",
    "status.registrations": "Kayıtlar",
    "status.none": "Hiç kayıt yok. 'openrunner configure' ile kayıt ekleyin.",
    "status.recent": "Son işler",
    "status.all": "Bütün işler",
    "status.idle": "Boşta",
    "status.job": "İş çalıştırıyor",
    "link.connected": "Bağlı",
    "link.disconnected": "Bağlı değil",
    "link.reconnecting": "Yeniden bağlanıyor",
    "link.ended": "Sona erdi",
    "link.failed": "Hata verdi; nedeni servisin log'unda yazar",
    "jobs.none": "Henüz hiç iş çalışmadı.",
    "jobs.pages": "Sayfalar",
    "jobs.page": "Sayfa {page} / {pages}",
    "jobs.newer": "Daha yeni",
    "jobs.older": "Daha eski",
    "job.missing": "Bu iş geçmişte yok. Eski işler silinir.",
    "job.unreadable": "Bu işin kaydı okunamıyor.",
    "job.github": "GitHub'da aç",
    "job.cancel": "İşi iptal et",
    "job.cancel.question": "Bu iş iptal edilsin mi? İş, GitHub'da iptal edilmiş olarak görünür.",
    "job.cancelling": "İptal ediliyor…",
    "job.steps": "Adımlar",
    "job.errors": "İşin hataları",
    "job.registration": "Kayıt",
    "job.repository": "Repository",
    "job.workflow": "Workflow",
    "job.event": "Event",
    "job.ref": "Branch veya tag",
    "job.commit": "Commit",
    "job.started": "Başlangıç",
    "job.duration": "Süre",
    "job.attempt": "Deneme",
    "state.running": "Çalışıyor",
    "state.success": "Başarılı",
    "state.failure": "Başarısız",
    "state.cancelled": "İptal edildi",
    "state.skipped": "Atlandı",
    "state.abandoned": "GitHub bağlantısı koptu",
    "state.cut": "Yarıda kesildi",
    "state.unreadable": "Okunamıyor",
    "state.pending": "Bekliyor",
    "restart": "Yeniden başlat",
    "restart.title": "Servisi yeniden başlat",
    "restart.about":
      "Servis yeni iş almaz, çalışan işlerin bitmesini bekler ve ardından yeniden başlar. Bundan sonra tekrar giriş yapmanız gerekir.",
    "restart.question":
      "Servis yeniden başlatılsın mı? Bekleme başladıktan sonra yeniden başlatma durdurulamaz.",
    "restart.busy": "Servis şu kayıtların işlerini süre sınırı olmadan bekler: {names}.",
    "restart.waiting":
      "Çalışan iş kalmayınca servis yeniden başlatılacak. Servis o zamana kadar yeni iş almaz.",
    "restart.impossible":
      "Servis kurulu link üzerinden başlatılmadığı için kendini yeniden başlatamaz. Servisi sunucuda yeniden başlatın.",
    "ask.back": "Vazgeç",
    "log.times": "Saatleri göster",
    "log.empty": "Bu adımın log'u yok.",
    "log.waiting": "Çıktı bekleniyor…",
    "log.more": "Daha fazla satır göster",
    "log.summary": "Özet",
    "time.h": "sa",
    "time.m": "dk",
    "time.s": "sn",
  },
};

export function language() {
  return document.documentElement.lang === "tr" ? "tr" : "en";
}

/** The text `key`; each `{name}` in it becomes the value of that name. */
export function t(key, values = {}) {
  const text = TEXTS[language()][key];
  return Object.entries(values).reduce(
    (filled, [name, value]) => filled.replace(`{${name}}`, () => String(value)),
    text,
  );
}

/** The text for the failure `code` of a call, which may be about `setting`. */
export function errorText(code, setting) {
  const key = `error.${code}`;
  const text = key in TEXTS.en ? t(key) : t("error.other", { code });
  return setting ? `${text} ${t("error.setting", { setting })}` : text;
}

/** The local date and time of `text`; a text that is no time stays as it is. */
export function dateTime(text) {
  const time = new Date(text);
  const format = new Intl.DateTimeFormat(language(), { dateStyle: "medium", timeStyle: "medium" });
  return Number.isNaN(time.getTime()) ? text : format.format(time);
}

/** The time of day of `text` in the time zone of the browser. */
export function clock(text) {
  const time = new Date(text);
  return Number.isNaN(time.getTime()) ? text : time.toTimeString().slice(0, 8);
}

/** The whole seconds from `start` to `end`, as hours, minutes and seconds. */
export function duration(start, end) {
  const seconds = Math.max(0, Math.round((new Date(end) - new Date(start)) / 1000));
  const parts = [
    [Math.floor(seconds / 3600), "time.h"],
    [Math.floor(seconds / 60) % 60, "time.m"],
    [seconds % 60, "time.s"],
  ];
  const first = parts.findIndex(([count]) => count > 0);
  const shown = first < 0 ? parts.slice(-1) : parts.slice(first);
  const space = language() === "tr" ? " " : "";
  return shown.map(([count, unit]) => `${count}${space}${t(unit)}`).join(" ");
}
