# معماری فنی — Iran Download Manager (ویندوز)

این پروژه سرور ندارد؛ تمام منطق داخل یک اپلیکیشن دسکتاپ (Rust + egui) است. افزونه‌های مرورگر از طریق یک HTTP server محلی با برنامه حرف می‌زنند.

## ۰-الف) خلاصه‌ی فنی و نمودار کلی

| مورد | مقدار |
|---|---|
| زبان / runtime | Rust (edition 2021)، برنامه‌ی native ویندوز (بدون runtime جدا) |
| UI | `eframe`/`egui` 0.31 |
| دیتابیس | ندارد؛ فایل JSON در `%APPDATA%\IranDownloadManager\downloads.json` |
| زیرساخت داده | بدون SQL، Redis، صف یا دیتابیس وکتور |
| وب‌سایت | صفحه‌ی ثابت روی nginx (`idm.asratech.ir`) برای دانلود برنامه و افزونه‌ها |

```mermaid
flowchart LR
    U([کاربر]) -->|استفاده| APP[برنامه‌ی ویندوز<br/>Rust + egui]
    EXT[افزونه Chrome / Firefox] -->|لینک و ویدیو از طریق HTTP محلی :6800| APP
    APP -->|دانلود چندتکه‌ای HTTP/HTTPS و FTP| NET[(سرورهای دانلود)]
    APP -->|HLS / DASH قطعه‌ها| NET
    APP -->|ذخیره‌ی لیست و تنظیمات| JSON[(downloads.json)]
    APP -->|بررسی نسخه‌ی جدید| GH[GitHub Releases API]
    U -->|دریافت exe و افزونه‌ها| WEB
```

## ۰-ب) پورت‌ها و نحوه‌ی بالا آمدن

| محیط | چه چیزی بالا می‌آید | آدرس |
|---|---|---|
| Development | `run-frontend.bat` (`cargo run`) | سرور محلی افزونه‌ها `127.0.0.1:6800` |
| Production | exe نصب‌شده (`Release\EXE`) | همان `127.0.0.1:6800` (فقط loopback، پورت در `server.rs`) |
| وب‌سایت | nginx روی سرور لینوکس | `https://idm.asratech.ir` |

Swagger و health ندارد؛ قرارداد HTTP محلی در بخش «قرارداد HTTP محلی» آمده است.

## ۰-ج) فایل‌های build/publish/اجرا در ریشه

| فایل | کار |
|---|---|
| `run-frontend.bat` | اجرای برنامه روی لوکال با `cargo run` داخل `WindowsForm\` (نام «frontend» قدیمی است؛ پروژه فقط یک بخش دارد) |
| `deploy-windows.bat` | تست‌ها، build، ساخت exe با نسخه‌ی `Cargo.toml` در `Release\EXE` و بسته‌های افزونه‌ها در `Release\Extensions` (`nopause` اختیاری) |
| `deploy-linux-website.bat` | آپلود صفحه‌ی `Website\idm`، فایل‌های دانلود و کانفیگ nginx روی سرور و reload (نیاز به OpenSSH؛ `IDM_SERVER_HOST`/`IDM_SERVER_USER` اختیاری) |

`Release\` و `Resource\` در `.gitignore` هستند و commit نمی‌شوند.

## Stack

| بخش | انتخاب |
|---|---|
| زبان | Rust (edition 2021) |
| UI | `eframe` / `egui` 0.31 (چند پنجره‌ی واقعی با viewport) + `egui_extras` |
| شبکه | `ureq` 2 (همگام، چند thread) |
| سرور محلی | `tiny_http` روی `127.0.0.1:6800` |
| ذخیره‌سازی | `serde_json` → `%APPDATA%\IranDownloadManager\downloads.json` (نوشتن اتمی با `.tmp` + rename) |
| Win32 | FFI مستقیم (`user32`, `shell32`, `crypt32`, `winmm`, `kernel32`) بدون crate اضافه |
| تست | `cargo test` (واحد + چند تست یکپارچه با سرور محلی) — ۵۲ تست؛ `ttf-parser` فقط برای تست پوشش فونت (dev-dependency) |

## ساختار `src/`

| فایل | مسئولیت |
|---|---|
| `main.rs` | نقطه‌ی ورود، تک‌نمونه‌بودن، ساخت پنجره‌ی اصلی، شروع سرور محلی |
| `app.rs` | همه‌ی UI (منو، جدول، سایدبار، دیالوگ‌ها، Options)، حلقه‌ی `tick` (صف، زمان‌بند، سهمیه، کلیپ‌بورد، ذخیره، درخواست‌های افزونه) |
| `model.rs` | `Download`، `Part`، `Settings` و زیرساختارهایش، دسته‌بندی، تطبیق دامنه/پسوند، `temp_path`، `move_file_any` |
| `engine.rs` | دانلود چندقطعه‌ای HTTP: probe، `plan_parts`، worker، resume، throttle (هر دانلود + سراسری)، `finish` |
| `hls.rs` | دانلود HLS: parse playlist، چهارتا‌چهارتا segment، AES-128-CBC داخلی، الحاق |
| `dash.rs` | دانلود DASH: parse MPD، دانلود بهترین ویدیو + صدا، ادغام fMP4 بدون ffmpeg |
| `ftp.rs` | دانلود FTP (حالت passive، ادامه با `REST`، یک اتصال) |
| `i18n.rs` | زبان رابط: `tr()`، دیکشنری فارسی، شکل‌دهی حروف و ترتیب بصری راست‌به‌چپ |
| `net.rs` | کلاینت مشترک `ureq` (پروکسی HTTP/SOCKS5/PAC، User-Agent)، `get()` با Authorization/Referer/Cookie، probe، grabber، ابزار URL |
| `server.rs` | `POST /add`، `GET /config`، زمان آخرین ارتباط افزونه |
| `tray.rs` | آیکن سینی، نمایش/جلو آوردن پنجره (Win32)، `raise_window` |
| `secret.rs` | رمزنگاری رمزها با Windows DPAPI |
| `sound.rs` | پخش صدا (`PlaySoundW` / `MessageBeep`) |
| `widgets.rs` | تم، رنگ‌ها، آیکون‌ها، نوار قطعه‌ها |

## جریان‌های اصلی

گرابر در `net::grab_links` یک صفحه را با `ureq` می‌گیرد و با `scraper` ویژگی‌های `href` و `src` را استخراج می‌کند. نشانی‌ها با `url` نسبت به نشانی نهایی پاسخ و تگ `base` حل می‌شوند. فقط طرح‌های HTTP، HTTPS و FTP نگه داشته می‌شوند و نشانی‌های تکراری پس از حذف fragment ادغام می‌شوند. صفحه‌های بزرگ‌تر از ۸ مگابایت خطا می‌دهند. در `grabber_dialog` فیلتر پسوند روی نتایج موجود اعمال می‌شود و دانلود فوری فقط فایل‌های انتخاب‌شدهٔ جدید را شروع می‌کند. گرابر JavaScript صفحه را اجرا نمی‌کند.

`batch_grabber::read_pages` ورودی متنی، CSV و صفحه‌گسترده را با سقف ۳۲ مگابایت می‌خواند. برای Excel از `calamine` و برای پیوندهای خارجی XLSX/XLSM از `zip` استفاده می‌شود. `scan_file` صفحه‌ها را در ترد پس‌زمینه بررسی می‌کند و نتیجهٔ هر صفحه را به `poll_grabber_batch` می‌فرستد. فایل‌های مطابق پسوند در فهرست متوقف‌شده قرار می‌گیرند و مسیرشان زیر `Grabber` در پوشهٔ دانلود اصلی ساخته می‌شود. نام پوشه از نشانی صفحه و هش آن مشتق می‌شود.

دکمهٔ گرابر در نوار ابزار دو گزینهٔ «دانلود از لینک» و «دانلود از فایل» دارد. گزینهٔ اول فرم بررسی یک صفحه و انتخاب فایل‌ها را نمایش می‌دهد. گزینهٔ دوم فرم انتخاب فایل متنی یا اکسل و اسکن گروهی را باز می‌کند.

**دانلود معمولی:** `Download` در `app.rs` ساخته می‌شود → `engine::start` thread می‌سازد → `prepare` (probe + `plan_parts` + ساخت فایل `.part`) → چند `worker` قطعه‌ها را با `Range` می‌گیرند → `finish` فایل را به نام نهایی منتقل می‌کند (`move_file_any`، پشتیبانی بین درایوها) و تاریخ سرور را اگر خواسته شده اعمال می‌کند.

**انتخاب موتور:** `engine::start` از روی آدرس تصمیم می‌گیرد: `ftp://` → `ftp::run`، `.m3u8` → `hls::run`، `.mpd` → `dash::run`، غیر آن → `engine::run`. پیشرفت HLS/DASH در `Download.hls` (`HlsState`) و بر حسب segment نگه‌داری می‌شود؛ DASH از resume پشتیبانی نمی‌کند.

**درخواست از مرورگر:** افزونه به `POST /add` می‌فرستد → ترد سرور `net::set_extra` (Referer/Cookie/UA) را ثبت می‌کند، پیام را در `mpsc` می‌گذارد و `tray::bring_to_front` پنجره را (حتی از سینی) جلو می‌آورد (چون `update()` روی پنجره‌ی مخفی اجرا نمی‌شود) → `tick` درخواست را می‌خواند و دیالوگ «Download File Info» (viewport مستقل، وسط مانیتور) را باز می‌کند.

**تنظیمات مشترک بین threadها:** `apply_runtime_settings` (در `app.rs`) هنگام شروع و بعد از OK در Options اجرا می‌شود: User-Agent و پروکسی (`net`)، لیست ورودها، سقف سرعت سراسری (`engine::GLOBAL_LIMIT_KBPS`)، تاریخ سرور (`model::USE_SERVER_DATE`) و JSON تنظیمات افزونه (`server::publish_config`).

**صف‌ها:** `Settings.queues` فهرست صف‌هاست (id صفر = صف اصلی)؛ هر دانلود `queue_id` دارد. `App.queues_running` مجموعه‌ی صف‌های در حال اجراست؛ `tick` برای هر صف تا `max_at_once` دانلود شروع می‌کند. زمان‌بند همه‌ی صف‌ها را با هم شروع/متوقف می‌کند.

**سهمیه و «When done»:** `tick` مجموع بایت‌های دانلودشده را در بازه‌ی چرخان می‌شمارد و در رسیدن به سقف همه را متوقف می‌کند. اکشن بعد از اتمام (`AfterAll`: خروج، خاموش، ری‌استارت، Sleep، Hibernate) با شمارش معکوس ۳۰ ثانیه‌ای و دکمه‌ی Cancel اجرا می‌شود.

## پروکسی، FTP و زبان

- **پروکسی:** `net::configure_proxy` کلاینت مشترک را می‌سازد؛ حالت‌ها: بدون پروکسی، تنظیمات ویندوز (رجیستری)، دستی (HTTP یا SOCKS5 با ویژگی `socks-proxy` در `ureq`) و **PAC**. برای PAC خود ویندوز اسکریپت را اجرا می‌کند (`WinHttpGetProxyForUrl`، بدون مفسر JS در برنامه)؛ نتیجه هر هاست ۵ دقیقه کش می‌شود و برای هر پروکسی یک کلاینت جدا ساخته می‌شود (`net::agent_for`).
- **FTP:** `ftp.rs` یک کلاینت ساده با `std::net` است (USER/PASS، TYPE I، SIZE، PASV، REST، RETR). پروکسی روی FTP اعمال نمی‌شود. پیشرفت با همان مدل `Part` نشان داده می‌شود و `engine::finish` فایل را نهایی می‌کند.
- **زبان:** `Settings.language`. egui شکل‌دهی عربی/فارسی و bidi ندارد، پس `i18n::tr` متن فارسی را با جدول اشکال حروف (Arabic Presentation Forms) می‌چسباند و به ترتیب بصری می‌برد؛ ارقام و کلمات لاتین سر جای خود می‌مانند و پرانتزها آینه می‌شوند. فونت Vazirmatn (OFL) در `assets/` به‌عنوان فونت جایگزین ثبت می‌شود. تمام متن‌های UI در `app.rs` با `tr("...")` رد می‌شوند و متنی که در دیکشنری نباشد انگلیسی می‌ماند. یک تست بررسی می‌کند همه‌ی گلیف‌های ترجمه‌ها در فونت هست. اسکرین‌شات فارسی: `IDM_LANG=fa iran-download-manager.exe --screenshot out.png`.

## موارد تکمیلی

- **Import/Export متنی:** با پسوند `.txt` خروجی هر خط یک لینک است؛ در ورود، فایلی که با `{` شروع نشود فهرست لینک حساب می‌شود (`urls_in_text`) و دانلودها متوقف و خارج از صف اضافه می‌شوند. منوی Tasks همین کار را با کلیپ‌بورد هم انجام می‌دهد.
- **کشیدن به صف:** کشیدن ردیف انتخاب‌شده یا نام فایل، ردیف‌ها را روی صف‌های سایدبار می‌برد (`queue_drop_target`، فایل کامل‌شده وارد صف نمی‌شود)؛ کشیدن از ستون‌های دیگر یک ردیف انتخاب‌نشده همان انتخاب بازه‌ای است. صف‌ها منوی راست‌کلیک هم دارند (`queue_context_menu`).
- **حذف و دکمه‌ی پیش‌فرض:** دیالوگ حذف گزینه‌ی «دوباره پرسیده نشود» دارد (`confirm_before_delete`، `delete_files_without_asking`؛ از تب عمومی تنظیمات دوباره فعال می‌شود). Enter در دیالوگ حذف «بله» و در «Download File Info» «Start Download» است.
- **پنجره‌های دیالوگ:** همه با `popup::dialog` (`src/app/popup.rs`) پنجره‌ی مستقل ویندوزند؛ بیرون از پنجره‌ی اصلی هم جابه‌جا می‌شوند و اندازه‌شان با محتوا تنظیم می‌شود. کلیدهای داخل دیالوگ باید از `ui.input` خوانده شوند، نه از ctx پنجره‌ی اصلی.
- **پنجره‌ی صف و زمان‌بندی:** `src/app/queue_window.rs`. هر صف `QueueSchedule` خودش را دارد (`should_start`/`should_stop`، تلاش دوباره، کارهای بعد از اتمام فقط وقتی صف واقعاً چیزی دانلود کرده باشد)؛ زمان‌بند قدیمی با `migrate_schedule` به صف اصلی منتقل می‌شود. «همگام‌سازی متناوب» فقط شروع طبق روز و بازه‌ی تکرار است و فایل کامل‌شده را دوباره دانلود نمی‌کند.
- **انتخاب با کادر:** کشیدن از ناحیه‌ی خالی جدول یا ردیف کادر انتخاب می‌سازد؛ جابه‌جایی ردیف به صف فقط از ردیف انتخاب‌شده یا آیکون و متن نام فایل است.
- **پاک‌سازی صف:** دکمه‌ی «Clear» زیر فهرست صف‌ها همه‌ی دانلودهای صف انتخاب‌شده را (`queue_download_ids`) به همان دیالوگ تأیید حذف می‌فرستد.
- **انتخاب بازه‌ای:** Shift+کلیک از آخرین ردیف کلیک‌شده (یا اگر نبود، اولین ردیف انتخاب‌شده‌ی قابل‌مشاهده) تا ردیف جدید را انتخاب می‌کند. فشردن ماوس با Shift انتخاب کشیدنی را شروع نمی‌کند تا مبدأ بازه عوض نشود.
- **پنل صف:** بعد از «Download Later» و افزودن گروهی (Grabber) اگر بیش از یک صف باشد، `queue_pick_dialog` صف را می‌پرسد (`Settings.queue_panel_on_later/batch`).
- **آنتی‌ویروس:** تب جدا؛ `Settings::should_scan` بر اساس فعال‌بودن، فرمان و پسوندها تصمیم می‌گیرد و `run_after_download` فرمان را در پس‌زمینه اجرا می‌کند.
- **قطع اینترنت:** `AfterAll::Disconnect` اتصال‌های VPN را با PowerShell قطع و `ipconfig /release` را اجرا می‌کند (آزادسازی IP ممکن است دسترسی ادمین بخواهد).
- **به‌روزرسانی:** منوی Help › Check for updates آخرین release گیت‌هاب را می‌خواند (`net::latest_release_tag`) و با `net::is_newer_version` مقایسه می‌کند.
- **Refresh address:** آدرس جدید اول probe می‌شود؛ اگر حجم فرق کند یا resume از دست برود پذیرفته نمی‌شود (`apply_refreshed_address`).

## هدرهای دانلود (شبیه Firefox)

همه‌ی درخواست‌های دانلود HTTP/HTTPS از `net::get` رد می‌شوند و هدرهای Firefox ویندوز را می‌فرستند: `User-Agent`، `Accept`، `Accept-Language`، `Connection`، `Upgrade-Insecure-Requests` و فقط روی HTTPS هدرهای `Sec-Fetch-*`. مقدار `Sec-Fetch-Site` بدون Referer برابر `none` است و با Referer برابر `same-origin` یا `cross-site` (حالت `same-site` تشخیص داده نمی‌شود).

- `Accept-Encoding` عمداً `identity` است، چون پاسخ فشرده جایگاه بایت‌ها در `Range` (ادامه و دانلود چندبخشی) را خراب می‌کند.
- ترتیب تعیین `User-Agent`: مقدار ارسالی افزونه‌ی مرورگر، سپس تنظیم دستی کاربر، سپس ثابت `USER_AGENT`. مقدار افزونه حفظ می‌شود چون بعضی کوکی‌ها به آن وابسته‌اند.
- نسخه‌ی Firefox فقط در ثابت `USER_AGENT` است و باید دستی به‌روز شود.
- اثر انگشت TLS و HTTP/1.1 مثل Firefox نیست؛ بعضی محافظ‌های ضدربات هنوز تفاوت را تشخیص می‌دهند.

## قرارداد HTTP محلی (`localhost:6800`)

| مسیر | متد | توضیح |
|---|---|---|
| `/add` | POST | بدنه‌ی JSON: `url` (اجباری)، `file_name`، `description`، `referrer`، `cookies`، `user_agent`. پاسخ `{"ok":true}` |
| `/config` | GET | تنظیمات افزونه: `auto_extensions`، `excluded_sites`، `block_key`، `intercept`، `video_button` |

سرور فقط روی `127.0.0.1` گوش می‌دهد. CORS همه‌ی originها را می‌پذیرد (افزونه‌ها از origin مرورگر می‌آیند)؛ به همین دلیل کوکی‌ها فقط در حافظه نگه داشته می‌شوند و روی دیسک نمی‌روند.

## داده و امنیت

- `downloads.json` شامل تنظیمات + لیست دانلودها است؛ فیلدهای جدید همه `#[serde(default)]` دارند تا فایل قدیمی بدون مشکل بالا بیاید.
- **رمزها:** رمز «Password Sites» با DPAPI (`secret.rs`) رمزنگاری و فقط به‌صورت `pass_enc` ذخیره می‌شود؛ رمز پروکسی اصلاً ذخیره نمی‌شود. کوکی مرورگر فقط در حافظه است.
- Referer و User-Agent هر دانلود در `Download` ذخیره می‌شود تا بعد از ری‌استارت هم ادامه‌ی دانلود کار کند.
- ورود Basic به‌صورت خودکار برای آدرس‌هایی اضافه می‌شود که با پیشوند یا هاست یک ردیف ذخیره‌شده بخوانند.
- فایل‌های موقت `.part` کنار فایل نهایی یا در «Temporary folder» تنظیم‌شده‌اند (نام: `<id>-<نام>.part`).

## افزونه‌ها (`extensions/`)

| فایل | نقش |
|---|---|
| `background.js` | مشترک Chrome و Firefox: منوی راست‌کلیک، رهگیری `downloads.onCreated` بر اساس `/config`، ارسال به `/add` همراه کوکی و UA، کلید «بگذار مرورگر دانلود کند» (`BYPASS`) |
| `media.js` | ثبت پاسخ‌های media هر تب (`webRequest`) برای ویدیوهای `blob:`/HLS/DASH |
| `content.js` | نشان «IDM» کنار لینک‌های دانلود (Shadow DOM) و رهگیری کلیک |
| `video.js` | دکمه‌ی «Download this video» روی ویدیو و پنل انتخاب منبع |
| `manifest.json` | Chrome: MV3 (service worker)، Firefox: MV2 (`persistent: true` برای نگه‌داشتن لیست media) |

## تنظیمات و Options

اولویت هر دانلود در `Download.priority` ذخیره می‌شود. حلقهٔ `tick` فایل‌های منتظر هر صف را بر اساس اولویت مرتب می‌کند و ترتیب فایل‌های هم‌اولویت را حفظ می‌کند. حالت کم‌مصرف در `Settings` ذخیره می‌شود و سقف مؤثر را از کمترین سقف فعال کل و حالت کم‌مصرف می‌گیرد. جستجو در `matches_view` روی نام، نشانی و توضیحات اعمال می‌شود.

تب‌ها: General · Connection · Downloads · Save To · File Types · Proxy · Sounds · Password Sites. هر تب یک شاخه‌ی `OptionsTab` در `options_dialog` است و مقادیرش در `Settings` (`model.rs`) ذخیره می‌شود.

## ساخت و انتشار

- اجرای لوکال: `run-frontend.bat` (`cargo run`).
- انتشار: `deploy-windows.bat` — تست‌ها را اجرا می‌کند، exe را می‌سازد و در `Release\EXE` (نام ثابت + نام تاریخ‌دار با نسخه‌ی `Cargo.toml`) می‌گذارد، افزونه‌ها را در `Release\Extensions\{Chrome,Firefox}` کپی و بسته‌ی `zip` (Chrome) و `xpi` (Firefox) را می‌سازد. نسخه‌ها از `Cargo.toml` و `manifest.json`ها خوانده می‌شوند.
- آیکن exe با `build.rs` و `rc.exe` (Windows SDK) تعبیه می‌شود؛ آیکن سینی و پنجره از `assets/icon.png` ساخته می‌شود (کتابخانه‌ی `image` فقط PNG را فعال دارد).

## محدودیت‌های شناخته‌شده

- HLS: فقط پخش غیرزنده؛ AES-128 پشتیبانی می‌شود (SAMPLE-AES و DRM نه)؛ کیفیت همیشه بهترین است. خروجی `.ts` (یا `.mp4` برای fMP4).
- DASH: ادغام داخلی فرض می‌کند fragmentها `base-data-offset` صریح ندارند؛ پخش خروجی روی ویدیوی واقعی هنوز تست نشده.
- ورود به سایت‌ها: فقط Basic. FTP: بدون TLS (FTPS) و بدون پروکسی؛ فقط حالت passive.
- فارسی: چیدمان پنجره‌ها آینه نمی‌شود (فقط متن راست‌به‌چپ می‌شود)؛ متن‌های پویا (پیام‌های خطای موتور، نام فایل‌ها) و برخی جمله‌های ساخته‌شده با `format!` ترجمه نمی‌شوند.
