/** The texts of the page in each language, and dates and durations. */

export const TEXTS = {
  en: {
    "menu.status": "Status",
    "menu.jobs": "Jobs",
    "menu.registrations": "Registrations",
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
      "Nothing was done, because the service could not start again with its config file. Its log has the reason.",
    "error.no_new_version": "No newer version is known any more.",
    "error.cannot_install":
      "The service cannot install a version itself. Run openrunner update on the server.",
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
    "error.operation_runs": "Another operation still runs. Try again when it is done.",
    "error.restarting": "The service waits for its restart, so nothing was started.",
    "error.unknown_registration": "This registration is not on this machine any more.",
    "error.one_token": "A token is needed.",
    "error.long_label": "A label can have 256 characters at most.",
    "error.app_connected": "This server has a GitHub App already.",
    "error.wrong_state":
      "The answer of GitHub is not for a connection that this server started in the last hour. If your GitHub account shows the new App under Settings > Developer settings > GitHub Apps, delete it there. Then start again with Connect to GitHub.",
    "error.setting": "Setting: {setting}.",
    "error.other": "The server had an error ({code}). Its log has the details.",
    "status.machine": "Machine",
    "status.version": "Version",
    "status.system": "System",
    "status.started": "Running since",
    "status.registrations": "Registrations",
    "status.none": "There is no registration. Add one on the Registrations page.",
    "status.recent": "Latest jobs",
    "status.all": "All jobs",
    "status.idle": "Idle",
    "hold.jobs":
      "No new job is taken: as many jobs run as this server may run at the same time ({limit}). The next jobs wait in the queue of GitHub.",
    "hold.disk":
      "No new job is taken: the disk of {path} has {free} free, and at least {min} is needed. The next jobs wait in the queue of GitHub.",
    "hold.unknown_disk":
      "No new job is taken: the free space of {path} cannot be read ({error}). The next jobs wait in the queue of GitHub.",
    "status.job": "Runs a job",
    "link.starting": "Starting, the service cleans up first",
    "link.connected": "Connected",
    "link.waiting": "Waits, no new job is taken. GitHub can show it as offline.",
    "link.disconnected": "Not connected",
    "link.reconnecting": "Reconnecting",
    "link.ended": "Ended",
    "link.failed":
      "Failed, tried again every minute; the log of the service has the reason",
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
    "update": "Install the update",
    "update.title": "Update",
    "update.available": "Version {version} is available.",
    "update.open": "Open the System page",
    "update.none": "No newer version is known. The service looks for one once a day.",
    "update.about":
      "Version {version} is available. After the installation the service takes no new job, waits for the running jobs and then restarts with the new version. You must sign in again after that.",
    "update.impossible":
      "Version {version} is available, but this service cannot install it itself. Run openrunner update on the server. On Linux, one run of the new install.sh there lets this page install later versions.",
    "update.question":
      "Install version {version}? The service restarts with it, and that cannot be stopped after the installation.",
    "settings.new_jobs": "Used by jobs that start later",
    "settings.at_once": "Used at once",
    "settings.restart": "These settings are used after a restart: {names}.",
    "settings.after_restart": "Used after a restart",
    "settings.next_command": "Used by the next command",
    "settings.registrations": "Settings of each registration",
    "settings.default": "As in the general settings",
    "settings.no_limit": "No limit",
    "settings.extra_env":
      "Environment variables of the jobs of this registration, one NAME=value on each line. Steps inside a container do not get them. Everyone who can open this page sees the values.",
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
    "settings.about.cache_server":
      "Keeps the caches of actions/cache, setup-node, Docker builds and similar tools on this server and not at GitHub. The first jobs after a change find no cache.",
    "settings.about.cache_server_max_size":
      "The size limit of the caches on this server, for all repositories together. The caches that were not used for the longest time go first. Example: 20GB.",
    "settings.about.history_max_days": "Jobs older than this number of days leave the history.",
    "settings.about.history_max_size":
      "The size limit of the history. The oldest jobs leave it first. Example: 5GB.",
    "settings.about.max_concurrent_jobs":
      "How many jobs may run at the same time on this server. The jobs of all registrations count together, and the others wait in the queue of GitHub. 0: no limit.",
    "settings.about.min_free_disk":
      "No new job is taken while a disk has less free space than this. Running jobs go on. Example: 10GB. 0: off.",
    "settings.about.log_level":
      "How much the service writes to its log: error the least, trace the most.",
    "settings.about.log_format":
      "The form of the service log: plain text, or one JSON object per line for a log collector.",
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
    "settings.about.auto_update":
      "Installs a new version without asking you. The service looks for one once a day and restarts with it after the running jobs.",
    "settings.about.github_app_sync":
      "Adds a registration for each repository that you choose for the GitHub App of the server, and removes the registration from this server when you choose the repository no more. Registrations that you added yourself stay as they are.",
    "settings.about.update_url": "The address that has the new versions.",
    "registrations.none": "There is no registration. Add one with the form below.",
    "registrations.add": "Add a registration",
    "registrations.remove": "Remove",
    "registrations.options": "More options",
    "app.title": "GitHub App",
    "app.none":
      "This server has no GitHub App. GitHub asks you to create one for this server in your account.",
    "app.connect": "Connect to GitHub",
    "app.connected": "The GitHub App {slug} of {owner} is connected.",
    "app.read": "It may see {count} repositories. Last read: {at}.",
    "app.read_failed": "The server could not read its repositories ({at}): {reason}",
    "app.install": "Choose the repositories on GitHub",
    "app.broken": "The server cannot use the file of its GitHub App: {reason}",
    "app.waiting": "The answer of GitHub waits until the running operation is done.",
    "app.left":
      "If your GitHub account shows the new App under Settings > Developer settings > GitHub Apps, delete it there before you start again.",
    "token": "Token",
    "token.kind": "Kind of token",
    "token.registration": "Registration token",
    "token.removal": "Removal token",
    "token.pat": "Personal access token (PAT)",
    "token.about": "It is used only for this step and is not saved.",
    "add.url": "Address on GitHub",
    "add.about.url": "The address of a repository, an organization or an enterprise.",
    "add.about.kind":
      "The registration token is in the command that GitHub shows under Settings > Actions > Runners > New self-hosted runner. It is valid for 1 hour. A classic PAT needs the repo scope for a repository and admin:org for an organization.",
    "add.name": "Runner name",
    "add.about.name": "The name that GitHub shows. Empty: the name of this machine.",
    "add.labels": "Labels",
    "add.about.labels": "Extra labels with a comma between them. Example: gpu,large.",
    "add.runner_group": "Runner group",
    "add.about.runner_group": "Empty: the default group.",
    "add.registration": "Registration name",
    "add.about.registration":
      "The name on this machine. Empty: the runner name. Letters, digits, '-', '_' and '.' can be used, with no '.' at the start.",
    "add.work": "Work directory",
    "add.about.work":
      "The name that is saved in the registration. Empty: _work. It does not change where jobs run.",
    "add.replace": "Replace the runner of the same name",
    "add.about.replace": "GitHub may have a runner of this name already. This one takes its place.",
    "add.no_default_labels": "Leave out the default labels",
    "add.about.no_default_labels":
      "The runner gets only the labels that you typed, so at least one is needed.",
    "add.ephemeral": "Run one job only",
    "add.about.ephemeral": "The registration runs one job and is removed after it.",
    "add.disable_update": "Tell GitHub that automatic updates are off",
    "add.about.disable_update": "It does not change how OpenRunner is updated.",
    "remove.label": "Remove {name}",
    "remove.question": "Remove the registration {name}?",
    "remove.about": "Its own values in the config file are removed too.",
    "remove.busy": "This registration runs a job. That job goes on to its end.",
    "remove.about.token":
      "The removal token is in the command that GitHub shows under Settings > Actions > Runners > the runner > Remove. It is valid for 1 hour and is not saved.",
    "remove.local": "Delete only the files on this machine",
    "remove.about.local":
      "GitHub is not asked, so no token is needed. A runner that GitHub still has stays in its list.",
    "operation.add.running": "The registration {name} is being added…",
    "operation.add.done": "The registration {name} was added.",
    "operation.add.failed": "The registration {name} was not added.",
    "operation.remove.running": "The registration {name} is being removed…",
    "operation.remove.done": "The registration {name} was removed.",
    "operation.remove.failed": "The registration {name} was not removed.",
    "operation.update.running": "Version {name} is being installed…",
    "operation.update.done":
      "Version {name} was installed. The service restarts with it when no job runs any more.",
    "operation.update.failed":
      "Version {name} was not installed. The service goes on with the version it has.",
    "operation.only_files":
      "If GitHub does not have this registration any more, choose to delete only the files.",
    "operation.on_github":
      "GitHub has the runner {name} (id {id}) now. Remove it there before you try again.",
    "operation.code.wrong_url":
      "The address is not that of a repository, an organization or an enterprise on https://github.com.",
    "operation.code.token_refused":
      "GitHub did not accept the token. It may be wrong, expired or for another address, or the address does not exist.",
    "operation.code.github_unreachable": "GitHub could not be reached.",
    "operation.code.github_failed":
      "GitHub answered with an error. The log of the service has the details.",
    "operation.code.no_group": "GitHub has no runner group of this name for this address.",
    "operation.code.no_labels": "Without the default labels, at least one label is needed.",
    "operation.code.wrong_name":
      "The registration name can have only letters, digits, '-', '_' and '.', with no '.' at the start.",
    "operation.code.name_taken":
      "This machine has a registration of this name already. Type another registration name.",
    "operation.code.leftover":
      "An interrupted change left a directory of this name. The log of the service names it. Delete it on the server.",
    "operation.code.taken_on_github":
      "GitHub has a runner of this name already. Type another runner name or choose to replace it.",
    "operation.code.not_saved": "It could not be saved on this machine.",
    "operation.code.broken_registration":
      "Its files cannot be used to ask GitHub. Choose to delete only the files.",
    "operation.code.files_left":
      "Not all of its files could be deleted. The log of the service has the details.",
    "operation.code.settings_kept":
      "Its values are still in the config file, because the service could not change that file. The log of the service has the reason.",
    "operation.code.release_unreachable": "The address that has the new versions could not be reached.",
    "operation.code.bad_release":
      "This version cannot be used. The log of the service has the reason.",
    "operation.code.not_trusted":
      "The downloaded file is not the signed one, so it was not used. The log of the service has the details.",
    "operation.code.not_installed":
      "The files could not be written on this machine. The log of the service has the reason.",
    "operation.code.internal": "The log of the service has the reason.",
    "operation.connect.running": "The GitHub App is being connected…",
    "operation.connect.done": "The GitHub App was connected. Choose its repositories on GitHub now.",
    "operation.connect.failed": "The GitHub App was not connected.",
    "operation.code.code_refused":
      "GitHub did not accept the code. A code is good for one hour and for one use. Start again with Connect to GitHub.",
    "operation.code.app_connected": "This server has a GitHub App already.",
    "ask.back": "Go back",
    "log.times": "Show times",
    "log.empty": "This step has no log.",
    "log.waiting": "Waiting for output…",
    "log.more": "Show more lines",
    "log.summary": "Summary",
    "time.h": "h",
    "time.m": "m",
    "time.s": "s",
    "time.ms": "ms",
  },
  tr: {
    "menu.status": "Durum",
    "menu.jobs": "İşler",
    "menu.registrations": "Kayıtlar",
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
      "İşlem yapılmadı, çünkü servis config dosyasıyla yeniden başlayamaz. Nedeni servisin log'unda yazar.",
    "error.no_new_version": "Artık bilinen yeni bir sürüm yok.",
    "error.cannot_install":
      "Servis yeni sürümü kendisi yükleyemez. Sunucuda openrunner update komutunu çalıştırın.",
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
    "error.operation_runs": "Başka bir işlem sürüyor. Bu işlem bitince yeniden deneyin.",
    "error.restarting": "Servis yeniden başlatılmayı beklediği için işlem başlatılmadı.",
    "error.unknown_registration": "Bu kayıt artık bu makinede yok.",
    "error.one_token": "Token girmeniz gerekir.",
    "error.long_label": "Bir label en çok 256 karakter olabilir.",
    "error.app_connected": "Bu sunucunun zaten bir GitHub App'i var.",
    "error.wrong_state":
      "GitHub'ın cevabı, bu sunucunun son bir saatte başlattığı bir bağlantıya ait değil. GitHub hesabınızda Settings > Developer settings > GitHub Apps altında yeni App görünüyorsa onu oradan silin. Ardından GitHub'a bağlan düğmesiyle yeniden başlayın.",
    "error.setting": "Ayar: {setting}.",
    "error.other": "Sunucuda bir hata oluştu ({code}). Ayrıntılar servisin log'unda yazar.",
    "status.machine": "Makine",
    "status.version": "Sürüm",
    "status.system": "Sistem",
    "status.started": "Çalışmaya başladı",
    "status.registrations": "Kayıtlar",
    "status.none": "Hiç kayıt yok. Kayıtlar sayfasından kayıt ekleyin.",
    "status.recent": "Son işler",
    "status.all": "Bütün işler",
    "status.idle": "Boşta",
    "hold.jobs":
      "Yeni iş alınmıyor. Bu sunucuda aynı anda en çok {limit} iş çalışabilir ve bu sınır dolu. Sonraki işler GitHub kuyruğunda bekler.",
    "hold.disk":
      "Yeni iş alınmıyor. {path} dizininin diskinde {free} boş alan var, en az {min} gerekiyor. Sonraki işler GitHub kuyruğunda bekler.",
    "hold.unknown_disk":
      "Yeni iş alınmıyor. {path} dizininin diskindeki boş alan okunamadı ({error}). Sonraki işler GitHub kuyruğunda bekler.",
    "status.job": "İş çalıştırıyor",
    "link.starting": "Başlıyor, servis önce temizlik yapıyor",
    "link.connected": "Bağlı",
    "link.waiting": "Bekliyor, yeni iş alınmıyor. GitHub'da Offline görünebilir.",
    "link.disconnected": "Bağlı değil",
    "link.reconnecting": "Yeniden bağlanıyor",
    "link.ended": "Sona erdi",
    "link.failed":
      "Hata verdi, dakikada bir yeniden denenir; nedeni servisin log'unda yazar",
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
    "update": "Güncellemeyi yükle",
    "update.title": "Güncelleme",
    "update.available": "{version} sürümü yayınlandı.",
    "update.open": "Sistem sayfasını aç",
    "update.none": "Bilinen yeni bir sürüm yok. Servis günde bir kez yeni sürüm olup olmadığına bakar.",
    "update.about":
      "{version} sürümü yayınlandı. Yükleme bitince servis yeni iş almaz, çalışan işlerin bitmesini bekler ve ardından yeni sürümle yeniden başlar. Bundan sonra tekrar giriş yapmanız gerekir.",
    "update.impossible":
      "{version} sürümü yayınlandı, ancak bu servis onu kendisi yükleyemez. Sunucuda openrunner update komutunu çalıştırın. Linux'ta yeni install.sh sunucuda bir kez çalıştırılırsa sonraki sürümler bu sayfadan yüklenebilir.",
    "update.question":
      "{version} sürümü yüklensin mi? Servis bu sürümle yeniden başlatılır. Yükleme bittikten sonra yeniden başlatma durdurulamaz.",
    "settings.new_jobs": "Sonra başlayan işlerde uygulananlar",
    "settings.at_once": "Hemen uygulananlar",
    "settings.restart": "Şu ayarlar servis yeniden başlatılınca uygulanır: {names}.",
    "settings.after_restart": "Yeniden başlatınca uygulananlar",
    "settings.next_command": "Sonraki komutta uygulananlar",
    "settings.registrations": "Kayıtların kendi ayarları",
    "settings.default": "Genel ayarla aynı",
    "settings.no_limit": "Sınır yok",
    "settings.extra_env":
      "Bu kaydın işlerine verilen environment variable'lar. Her satıra bir AD=değer yazılır. Container içindeki adımlar bunları almaz. Bu sayfayı açabilen herkes değerleri görür.",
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
    "settings.about.cache_server":
      "actions/cache, setup-node, Docker build ve benzeri araçların cache'leri GitHub yerine bu sunucuda saklanır. Ayar değişince ilk işler cache bulamaz.",
    "settings.about.cache_server_max_size":
      "Bu sunucudaki cache'lerin, bütün repository'ler için toplam boyut sınırı. Önce en uzun süredir kullanılmayan cache'ler silinir. Örnek: 20GB.",
    "settings.about.history_max_days": "Bu gün sayısından eski işler geçmişten silinir.",
    "settings.about.history_max_size":
      "İş geçmişinin boyut sınırı. Önce en eski işler silinir. Örnek: 5GB.",
    "settings.about.max_concurrent_jobs":
      "Bu sunucuda aynı anda en fazla kaç işin çalışacağı. Bütün kayıtların işleri birlikte sayılır, diğer işler GitHub'da sırada bekler. 0: sınır yok.",
    "settings.about.min_free_disk":
      "Bir diskteki boş alan bu değerin altına inince yeni iş alınmaz. Çalışan işler devam eder. Örnek: 10GB. 0: kapalı.",
    "settings.about.log_level":
      "Servisin log'una yazılan satırların miktarı. error en az, trace en çok satırı yazar.",
    "settings.about.log_format":
      "Servis log'unun biçimi. text düz metin yazar, json her satırı log toplayıcılar için bir JSON nesnesi olarak yazar.",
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
    "settings.about.auto_update":
      "Yeni sürümü size sormadan otomatik yükler. Servis günde bir kez yeni sürüm olup olmadığına bakar ve çalışan işler bitince yeni sürümle yeniden başlar.",
    "settings.about.github_app_sync":
      "Sunucunun GitHub App'i için seçtiğiniz her repoya bir kayıt ekler. Bir repoyu seçimden çıkardığınızda o reponun kaydını bu sunucudan kaldırır. Kendi eklediğiniz kayıtlara dokunmaz.",
    "settings.about.update_url": "Yeni sürümlerin bulunduğu adres.",
    "registrations.none": "Hiç kayıt yok. Aşağıdaki formla kayıt ekleyin.",
    "registrations.add": "Kayıt ekle",
    "registrations.remove": "Sil",
    "registrations.options": "Diğer seçenekler",
    "app.title": "GitHub App",
    "app.none":
      "Bu sunucunun GitHub App'i yok. GitHub, hesabınızda bu sunucu için bir App oluşturmanızı ister.",
    "app.connect": "GitHub'a bağlan",
    "app.connected": "{owner} hesabındaki {slug} adlı GitHub App bağlı.",
    "app.read": "App {count} repoyu görebiliyor. Son okuma: {at}.",
    "app.read_failed": "Sunucu, App'in repolarını okuyamadı ({at}): {reason}",
    "app.install": "Repoları GitHub'da seç",
    "app.broken": "Sunucu, GitHub App dosyasını kullanamıyor: {reason}",
    "app.waiting": "GitHub'ın cevabı, süren işlem bitene kadar bekliyor.",
    "app.left":
      "GitHub hesabınızda Settings > Developer settings > GitHub Apps altında yeni App görünüyorsa, yeniden başlamadan önce onu oradan silin.",
    "token": "Token",
    "token.kind": "Token türü",
    "token.registration": "Registration token",
    "token.removal": "Removal token",
    "token.pat": "Personal access token (PAT)",
    "token.about": "Token yalnızca bu işlemde kullanılır ve kaydedilmez.",
    "add.url": "GitHub adresi",
    "add.about.url": "Repository, organization veya enterprise adresi.",
    "add.about.kind":
      "Registration token, GitHub'da Settings > Actions > Runners > New self-hosted runner sayfasındaki komutta yazar ve 1 saat geçerlidir. Classic PAT için repository'de repo, organization'da admin:org yetkisi gerekir.",
    "add.name": "Runner adı",
    "add.about.name": "GitHub'da görünen ad. Boşsa bu makinenin adı kullanılır.",
    "add.labels": "Label'lar",
    "add.about.labels": "Eklenecek label'lar. Aralarına virgül koyun. Örnek: gpu,large.",
    "add.runner_group": "Runner group",
    "add.about.runner_group": "Boşsa varsayılan grup kullanılır.",
    "add.registration": "Kayıt adı",
    "add.about.registration":
      "Kaydın bu makinedeki adı. Boşsa runner adı kullanılır. Harf (a-z), rakam, '-', '_' ve '.' kullanılabilir. Ad '.' ile başlayamaz.",
    "add.work": "Çalışma dizini",
    "add.about.work":
      "Kayda yazılan dizin adı. Boşsa _work kullanılır. İşlerin çalıştığı dizin değişmez.",
    "add.replace": "Aynı adlı runner'ın yerine geç",
    "add.about.replace": "GitHub'da bu adda bir runner varsa yeni kayıt onun yerini alır.",
    "add.no_default_labels": "Varsayılan label'lar eklenmesin",
    "add.about.no_default_labels":
      "Runner yalnızca yazdığınız label'ları alır. Bu yüzden en az bir label yazmanız gerekir.",
    "add.ephemeral": "Tek iş çalıştır",
    "add.about.ephemeral": "Kayıt tek bir iş çalıştırır ve ardından silinir.",
    "add.disable_update": "GitHub'a otomatik güncellemenin kapalı olduğunu bildir",
    "add.about.disable_update": "OpenRunner'ın güncellenme biçimi değişmez.",
    "remove.label": "{name} kaydını sil",
    "remove.question": "{name} kaydı silinsin mi?",
    "remove.about": "Kaydın config dosyasındaki kendi ayarları da silinir.",
    "remove.busy": "Bu kayıt şu anda bir iş çalıştırıyor. Bu iş sonuna kadar çalışır.",
    "remove.about.token":
      "Removal token, GitHub'da Settings > Actions > Runners > runner'ın adı > Remove sayfasındaki komutta yazar. 1 saat geçerlidir ve kaydedilmez.",
    "remove.local": "Yalnızca bu makinedeki dosyaları sil",
    "remove.about.local":
      "GitHub'a istek gönderilmez, bu yüzden token gerekmez. Runner GitHub'da duruyorsa listede kalır.",
    "operation.add.running": "{name} kaydı ekleniyor…",
    "operation.add.done": "{name} kaydı eklendi.",
    "operation.add.failed": "{name} kaydı eklenemedi.",
    "operation.remove.running": "{name} kaydı siliniyor…",
    "operation.remove.done": "{name} kaydı silindi.",
    "operation.remove.failed": "{name} kaydı silinemedi.",
    "operation.update.running": "{name} sürümü yükleniyor…",
    "operation.update.done":
      "{name} sürümü yüklendi. Çalışan iş kalmayınca servis bu sürümle yeniden başlatılacak.",
    "operation.update.failed": "{name} sürümü yüklenemedi. Servis şu anki sürümüyle çalışmayı sürdürüyor.",
    "operation.only_files":
      "Bu kayıt GitHub'da artık yoksa yalnızca bu makinedeki dosyaları silmeyi seçin.",
    "operation.on_github":
      "GitHub'da {name} adlı runner (id {id}) oluştu. Yeniden denemeden önce onu GitHub'dan silin.",
    "operation.code.wrong_url":
      "Adres, https://github.com üzerindeki bir repository, organization veya enterprise adresi değil.",
    "operation.code.token_refused":
      "GitHub token'ı kabul etmedi. Token yanlış, süresi dolmuş veya başka bir adrese ait olabilir. Adres de yanlış olabilir.",
    "operation.code.github_unreachable": "GitHub'a ulaşılamadı.",
    "operation.code.github_failed":
      "GitHub hata cevabı verdi. Ayrıntılar servisin log'unda yazar.",
    "operation.code.no_group": "GitHub'da bu adres için bu adda bir runner group yok.",
    "operation.code.no_labels":
      "Varsayılan label'lar eklenmeyecekse en az bir label yazmanız gerekir.",
    "operation.code.wrong_name":
      "Kayıt adında yalnızca harf (a-z), rakam, '-', '_' ve '.' kullanılabilir. Ad '.' ile başlayamaz.",
    "operation.code.name_taken": "Bu makinede bu adda bir kayıt var. Başka bir kayıt adı yazın.",
    "operation.code.leftover":
      "Yarıda kesilen bir işlemden bu adda bir dizin kaldı. Dizinin yolu servisin log'unda yazar. Dizini sunucuda silin.",
    "operation.code.taken_on_github":
      "GitHub'da bu adda bir runner var. Başka bir runner adı yazın veya onun yerine geçmeyi seçin.",
    "operation.code.not_saved": "Kayıt bu makineye kaydedilemedi.",
    "operation.code.broken_registration":
      "Kaydın dosyaları GitHub'a istek göndermek için kullanılamıyor. Yalnızca bu makinedeki dosyaları silmeyi seçin.",
    "operation.code.files_left":
      "Kaydın bütün dosyaları silinemedi. Ayrıntılar servisin log'unda yazar.",
    "operation.code.settings_kept":
      "Kaydın ayarları config dosyasında kaldı, çünkü servis bu dosyayı değiştiremedi. Nedeni servisin log'unda yazar.",
    "operation.code.release_unreachable": "Yeni sürümlerin bulunduğu adrese ulaşılamadı.",
    "operation.code.bad_release": "Bu sürüm kullanılamıyor. Nedeni servisin log'unda yazar.",
    "operation.code.not_trusted":
      "İndirilen dosya imzalı dosyayla aynı olmadığı için kullanılmadı. Ayrıntılar servisin log'unda yazar.",
    "operation.code.not_installed":
      "Dosyalar bu makineye yazılamadı. Nedeni servisin log'unda yazar.",
    "operation.code.internal": "Nedeni servisin log'unda yazar.",
    "operation.connect.running": "GitHub App bağlanıyor…",
    "operation.connect.done": "GitHub App bağlandı. Şimdi repolarını GitHub'da seçin.",
    "operation.connect.failed": "GitHub App bağlanamadı.",
    "operation.code.code_refused":
      "GitHub kodu kabul etmedi. Bir kod bir saat geçerlidir ve bir kez kullanılır. GitHub'a bağlan düğmesiyle yeniden başlayın.",
    "operation.code.app_connected": "Bu sunucunun zaten bir GitHub App'i var.",
    "ask.back": "Vazgeç",
    "log.times": "Saatleri göster",
    "log.empty": "Bu adımın log'u yok.",
    "log.waiting": "Çıktı bekleniyor…",
    "log.more": "Daha fazla satır göster",
    "log.summary": "Özet",
    "time.h": "sa",
    "time.m": "dk",
    "time.s": "sn",
    "time.ms": "ms",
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

/** A count of a unit of time, such as `7ms`. */
function amount(count, unit) {
  return `${count}${language() === "tr" ? " " : ""}${t(unit)}`;
}

/** A time that can be shorter than a second. */
export function elapsed(milliseconds) {
  return milliseconds < 1000 ? amount(milliseconds, "time.ms") : duration(0, milliseconds);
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
  return shown.map(([count, unit]) => amount(count, unit)).join(" ");
}
