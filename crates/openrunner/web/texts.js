/** The texts of the page in each language, and dates and durations. */

export const TEXTS = {
  en: {
    "menu.status": "Status",
    "menu.jobs": "Jobs",
    "menu.settings": "Settings",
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
    "error.offline": "The server cannot be reached.",
    "error.wrong_login": "The username or the password is wrong.",
    "error.timeout": "The server took too long to answer.",
    "error.not_found": "This page does not exist.",
    "error.not_running": "This job is not running any more.",
    "error.no_restart": "The service cannot restart itself.",
    "error.cannot_start":
      "The service was not restarted, because it could not start with its config file. Its log has the reason.",
    "error.bad_request": "The server did not understand the request. Load the page again.",
    "error.broken_file":
      "The config file has an error, so its settings cannot be shown. The log of the service has the reason.",
    "error.cannot_serve":
      "Nothing was saved, because the service could not start with this change. Its log has the reason.",
    "error.file_changed":
      "Nothing was saved, because the config file was changed in between. Load the settings again. What you typed is lost then.",
    "error.invalid_setting": "Nothing was saved, because a value cannot be used.",
    "error.locked": "Nothing was saved, because an environment variable sets this value.",
    "error.read_only":
      "The settings cannot be changed here, because the service cannot write to its config file.",
    "error.too_large": "Nothing was saved, because the change is too large.",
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
    "settings.new_jobs": "Used by jobs that start later",
    "settings.at_once": "Used at once",
    "settings.restart": "These settings are used after a restart: {names}.",
    "settings.after_restart": "Used after a restart",
    "settings.next_command": "Used by the next command",
    "settings.registrations": "Settings of each registration",
    "settings.default": "As in the general settings",
    "settings.no_limit": "No limit",
    "settings.no_names": "There is no registration.",
    "settings.locked": "An environment variable sets this, so it cannot be changed here.",
    "settings.save": "Save changes",
    "settings.saved": "The changes were saved.",
    "settings.same": "There is no change to save.",
    "settings.reload": "Load the settings again",
    "settings.leave": "Leave the page",
    "settings.ask.leave": "There are unsaved changes. They are lost when you leave the page.",
    "settings.ask.web_url":
      "Change web_url? The page then opens only at the new address and at the own address of the server (127.0.0.1).",
    "settings.ask.web_listen":
      "Turn the web interface off? This page does not open any more after the next restart. Only an edit of the config file on the server turns it on again.",
    "settings.about.default_image":
      "The image for a job that runs in a container and names no image of its own.",
    "settings.about.execution_mode":
      "Where jobs run. host: on this machine. container: in a Docker container. auto: where the job asks for.",
    "settings.about.fork_pull_requests_disabled":
      "The marked registrations refuse the jobs of pull requests from forks.",
    "settings.about.cache_max_size":
      "The size limit of the cache for actions and tools. Example: 10GB.",
    "settings.about.history_max_days": "Jobs older than this number of days leave the history.",
    "settings.about.history_max_size":
      "The size limit of the history. The oldest jobs leave it first. Example: 5GB.",
    "settings.about.log_level":
      "How much the service writes to its log: error the least, trace the most.",
    "settings.about.web_url":
      "The https address of this page behind a reverse proxy. Empty: the page opens only at the own address of the server.",
    "settings.about.data_dir":
      "The directory of the registrations, the work and the caches. A change does not move the old directory.",
    "settings.about.bin_link": "The link to the installed version. An update changes it.",
    "settings.about.metrics_listen":
      "The address of the Prometheus metrics. Example: 127.0.0.1:9090. Empty: off.",
    "settings.about.web_listen":
      "The address of this page on the server. Example: 127.0.0.1:8090. Empty: the web interface is off.",
    "settings.about.reported_version": "The version that GitHub is told.",
    "settings.about.label": "The label that a new registration gets.",
    "settings.about.update_url": "The address that has the new versions.",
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
    "menu.settings": "Ayarlar",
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
    "error.offline": "Sunucuya ulaşılamıyor.",
    "error.wrong_login": "Kullanıcı adı veya şifre yanlış.",
    "error.timeout": "Sunucu zamanında cevap vermedi.",
    "error.not_found": "Bu sayfa bulunamadı.",
    "error.not_running": "Bu iş artık çalışmıyor.",
    "error.no_restart": "Servis kendini yeniden başlatamaz.",
    "error.cannot_start":
      "Servis yeniden başlatılmadı, çünkü config dosyasıyla başlayamaz. Nedeni servisin log'unda yazar.",
    "error.bad_request": "Sunucu isteği anlamadı. Sayfayı yenileyin.",
    "error.broken_file":
      "Config dosyasında hata olduğu için ayarlar gösterilemiyor. Nedeni servisin log'unda yazar.",
    "error.cannot_serve":
      "Hiçbir değişiklik kaydedilmedi, çünkü servis bu değişiklikle başlayamaz. Nedeni servisin log'unda yazar.",
    "error.file_changed":
      "Hiçbir değişiklik kaydedilmedi, çünkü config dosyası bu arada değişti. Ayarları yeniden yükleyin. Yükleyince yazdıklarınız silinir.",
    "error.invalid_setting": "Hiçbir değişiklik kaydedilmedi, çünkü bir değer kullanılamaz.",
    "error.locked":
      "Hiçbir değişiklik kaydedilmedi, çünkü bu değeri bir environment variable belirliyor.",
    "error.read_only":
      "Ayarlar buradan değiştirilemez, çünkü servis config dosyasına yazamıyor.",
    "error.too_large": "Hiçbir değişiklik kaydedilmedi, çünkü değişiklik çok büyük.",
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
    "settings.new_jobs": "Sonra başlayan işlerde uygulananlar",
    "settings.at_once": "Hemen uygulananlar",
    "settings.restart": "Şu ayarlar servis yeniden başlatılınca uygulanır: {names}.",
    "settings.after_restart": "Yeniden başlatınca uygulananlar",
    "settings.next_command": "Sonraki komutta uygulananlar",
    "settings.registrations": "Kayıtların kendi ayarları",
    "settings.default": "Genel ayarla aynı",
    "settings.no_limit": "Sınır yok",
    "settings.no_names": "Hiç kayıt yok.",
    "settings.locked":
      "Bu değeri bir environment variable belirliyor. Bu yüzden değer buradan değiştirilemez.",
    "settings.save": "Değişiklikleri kaydet",
    "settings.saved": "Değişiklikler kaydedildi.",
    "settings.same": "Kaydedilecek değişiklik yok.",
    "settings.reload": "Ayarları yeniden yükle",
    "settings.leave": "Sayfadan çık",
    "settings.ask.leave": "Kaydedilmemiş değişiklikler var. Sayfadan çıkarsanız silinirler.",
    "settings.ask.web_url":
      "web_url değiştirilsin mi? Sayfa bundan sonra yalnızca yeni adresten ve sunucunun kendi adresinden (127.0.0.1) açılır.",
    "settings.ask.web_listen":
      "Web arayüzü kapatılsın mı? Servis yeniden başlatılınca bu sayfa artık açılmaz. Arayüz ancak sunucudaki config dosyası düzenlenerek yeniden açılabilir.",
    "settings.about.default_image":
      "Container içinde çalışan ve kendi image'ını belirtmeyen işlerin image'ı.",
    "settings.about.execution_mode":
      "İşlerin çalıştığı yer. host: bu makine. container: Docker container'ı. auto: işin istediği yer.",
    "settings.about.fork_pull_requests_disabled":
      "İşaretli kayıtlar, fork'lardan gelen pull request'lerin işlerini reddeder.",
    "settings.about.cache_max_size":
      "Action ve tool cache'inin boyut sınırı. Örnek: 10GB.",
    "settings.about.history_max_days": "Bu gün sayısından eski işler geçmişten silinir.",
    "settings.about.history_max_size":
      "İş geçmişinin boyut sınırı. Önce en eski işler silinir. Örnek: 5GB.",
    "settings.about.log_level":
      "Servisin log'una yazılan satırların miktarı. error en az, trace en çok satırı yazar.",
    "settings.about.web_url":
      "Bu sayfanın reverse proxy arkasındaki https adresi. Boşsa sayfa yalnızca sunucunun kendi adresinden açılır.",
    "settings.about.data_dir":
      "Kayıtların, çalışma dizinlerinin ve cache'lerin bulunduğu dizin. Değişiklik, eski dizini taşımaz.",
    "settings.about.bin_link": "Kurulu sürümü gösteren link. Güncelleme bu link'i değiştirir.",
    "settings.about.metrics_listen":
      "Prometheus metriklerinin adresi. Örnek: 127.0.0.1:9090. Boşsa kapalıdır.",
    "settings.about.web_listen":
      "Bu sayfanın sunucudaki adresi. Örnek: 127.0.0.1:8090. Boşsa web arayüzü kapalıdır.",
    "settings.about.reported_version": "GitHub'a bildirilen sürüm.",
    "settings.about.label": "Yeni kayıtlara eklenen label.",
    "settings.about.update_url": "Yeni sürümlerin bulunduğu adres.",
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
