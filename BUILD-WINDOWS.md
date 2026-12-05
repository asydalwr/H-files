# تعليمات بناء H-files 1.0.0 على Windows

هذا الدليل يشرح خطوات بناء وتشغيل واختبار وتغليف **H-files 1.0.0** على نظام Windows (المبني على Arke v0.11.0 برخصة AGPL-3.0).

## 1. المتطلبات الأساسية

- **نظام التشغيل:** Windows 10 (الإصدار 1809 / البنية 17763 أو أحدث) أو Windows 11.
- **Rust via rustup:** ثبّت `rustup` من [rustup.rs](https://rustup.rs/). المشروع يثبّت إصدار السلسلة تلقائياً من ملف `rust-toolchain.toml` (`1.100.0` مع الهدف `x86_64-pc-windows-msvc` ومكوّنات `rustfmt` و`clippy` و`rust-src`).
- **أدوات Visual Studio C++:** ثبّت **Visual Studio Build Tools** مع حزمة *Desktop development with C++* و**Windows 10/11 SDK** (مطلوبة لـ MSVC وربط موارد ويندوز `hay.rc`).
- **اختياري للاختبارات السريعة:** `cargo-nextest` (`cargo install cargo-nextest --locked`).
- **اختياري لبناء المثبّت:** **Inno Setup 6.7.4 أو أحدث** (الإصدارات الأقدم من 6.7.4 تمرّر RedirectionGuard إلى `hay.exe`، لذا يرفضها ملف `installer/hay.iss`). إذا أردت واجهة عربية للمثبّت نفسه، تأكد من وجود ملف `Arabic.isl` في مجلد `Languages` داخل تثبيت Inno Setup (ويتم تفعيله تلقائياً عند وجوده).

## 2. البناء والتشغيل

افتح PowerShell أو Command Prompt داخل مجلد المشروع `hay\`:

```powershell
# بناء نسخة الإنتاج (Release)
cargo build --release --locked
```

سينتج الملف التنفيذي في:

```text
target\release\hay.exe
```

لتشغيل نسخة التطوير مباشرة (اختصار معرّف في `.cargo/config.toml`):

```powershell
cargo hay
```

لتشغيل H-files باللغة العربية إجبارياً (حتى لو كان نظام Windows بالإنجليزية):

```powershell
$env:HAY_LANG = "ar"
.\target\release\hay.exe
```

## 3. تشغيل الاختبارات وفحص الكود (Lint)

```powershell
# تشغيل جميع اختبارات مساحة العمل (بـ nextest أو cargo test العادي)
cargo nextest run --workspace
# أو:
cargo test --workspace

# فحص Clippy الصارم (مطابق لـ CI)
cargo lint
```

الاختبارات الأهم للتحقق من العربية وإعادة التسمية:
- `ui_text_comes_from_locales` (التحقق من وجود كل مفتاح في اللغات الثماني).
- `access_tests` (عدم تعارض حروف الوصول في القوائم العربية).
- `locale_tests` (توجيه `ar` / `ar-EG` / `ar-SA` وتعيين `text_locale` لـ DirectWrite).
- `the_title_keeps_the_count_apart_from_the_name` (عناوين مركز العمليات بالعربية).
- `every_command_is_named_in_every_language` (أسماء الأوامر في لوحة الأوامر).
- اختبارات `folder_handler` (التأكد من تسجيل وفك تسجيل `Win+E` عبر `{52205fd8-5dfb-447d-801a-d0b52f2e83e1}` ومعرّف `HAY_CLSID` الجديد `{FF9ABB7F-124C-48B3-AAC6-C46461AB5A6C}`).

## 4. بناء ملف التثبيت (Installer)

بعد بناء `target\release\hay.exe` ونسخه إلى `dist\hay-1.0.0.exe` (أو استخدام `cargo xtask build`):

```powershell
mkdir dist -Force
copy target\release\hay.exe dist\hay-1.0.0.exe
iscc /DAppVersion=1.0.0 /DArch=x64 /DSourceExe=..\dist\hay-1.0.0.exe /O..\dist installer\hay.iss
```

سينتج ملف المثبّت في `dist\hay-1.0.0-setup.exe`.

## 5. إعدادات ما قبل النشر العام

- **التحديث التلقائي:** متغير البيئة `HAY_RELEASES_REPO` فارغ افتراضياً (التحقق من التحديثات معطّل). عند إنشاء مستودع GitHub خاص بـ H-files، مرّره أثناء البناء مثل:
  ```powershell
  $env:HAY_RELEASES_REPO = "owner/H-files"
  $env:HAY_CHANNEL = "stable"
  cargo build --release --locked
  ```
- **روابط التوثيق:** حدّث روابط التحميل والإصدارات في ملفات `README*.md` و`installer/hay.iss` من `Koimsurai/Arke` إلى مستودع H-files الخاص بك مع الإبقاء على إسناد المصدر الأصلي ورخصة AGPL-3.0.

## 6. قائمة تحقق RTL على Windows (ما تم وما بقي)

### ما تم تنفيذه في الكود
- **تشكيل وربط الحروف العربية:** `text_locale("ar", ...)` يمرّر `ar-SA` (أو إقليم النظام العربي إن وُجد) إلى DirectWrite فيظهر النص العربي متصلاً ومشكّلاً بشكل سليم.
- **عكس تخطيط هيكل النافذة الرئيسي (`is_rtl()`):** عند اختيار العربية، ينتقل الشريط الجانبي (Sidebar) إلى **اليمين** وتنتقل لوحات الملفات إلى **اليسار**، مع عكس موضع وحساب سحب مقبض تغيير عرض الشريط الجانبي (`render_sidebar_edge`)، وحساب فاصل اللوحتين (`drag_pane_gutter`)، ومنطقة إفلات التبويبات المثبّتة (`pin_drop_zone`)، ودرج المعاينة المنبثق عند طي الشريط الجانبي (`render_peek`).

### قيود GPUI التي تبقى بحاجة لاختبار/تطوير على Windows
- محرك النص في `third_party/gpui-pre-windows` لا يضبط `DWRITE_READING_DIRECTION_RIGHT_TO_LEFT` حالياً؛ لذلك تبقى محاذاة الفقرات المختلطة (BiDi)، وحركة المؤشر والتحديد داخل مربعات النص، وترتيب أعمدة قائمة الملفات، واتجاه بعض الأيقونات السهمية بنمط LTR.
- يُنصح بعد البناء على Windows باختبار: سحب حافة الشريط الجانبي من اليمين، سحب الفاصل بين اللوحتين عند تفعيل العرض المقسّم، فتح/طي الشريط الجانبي (`Ctrl+B`)، والبحث بكلمات التاريخ العربية مثل `dm:اليوم` و`dm:الأسبوع` و`dm:الشهر`.
