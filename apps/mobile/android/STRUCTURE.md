# Dias Mobile — Cấu trúc thư mục

App Android native (Kotlin + Jetpack Compose + Material3), package gốc `com.theowlops.dias`.

## Sơ đồ

```
app/src/main/java/com/theowlops/dias/
├── MainActivity.kt          # Activity duy nhất: edge-to-edge, cung cấp API + settings
├── DiasApp.kt               # Gốc UI: setup wizard / tab navigation (Chat ↔ Settings)
├── api/
│   └── DiasApi.kt           # Retrofit service gọi backend Dias
├── data/
│   ├── Models.kt            # Data class dùng chung
│   └── Preferences.kt       # SettingsRepository (DataStore): server URL, provider, setup flag
├── core/
│   └── ui/
│       ├── theme/           # DiasTheme: dark (#1a1a1a) + light, shapes, typography
│       ├── motion/          # DiasMotion: durations/easings tập trung, haptics, reduced-motion
│       └── components/      # Component dùng chung: DiasiAvatar, AnimatedComponents
└── feature/
    ├── chat/                # ChatScreen, ChatEmptyState (màn hình chat chính)
    ├── settings/            # SettingsScreen
    └── setup/               # SetupWizard (onboarding lần đầu)
```

## Quy ước

- **feature/**: mỗi tính năng một package riêng, tự chứa UI của nó. Thêm tính năng mới
  (ví dụ `feature/bots/`) thì tạo package mới, không trộn vào chỗ khác.
- **core/ui/**: chỉ chứa thứ dùng chung toàn app (theme, motion, component chung).
  Không import ngược từ `core` vào `feature`.
- **data/**: repository + model. UI không gọi API trực tiếp ngoài `feature` hiện tại
  (mục tiêu sau: chuyển sang ViewModel).
- Animation tuân theo `DiasMotion` (thời gian/easing thống nhất), không hardcode số lẻ
  trong từng màn hình.
- Ngôn ngữ UI mặc định: tiếng Việt.

## Build

```bash
cd android
./gradlew :app:assembleDebug
```

APK debug: `app/build/outputs/apk/debug/app-debug.apk`.
