# zl-sv

Hệ thống nhắn tin Zalo cá nhân viết bằng Rust:

- **`zl-server`** chạy 24/7 trên một máy Linux trong tailnet. Server đăng nhập tài khoản Zalo, nhận và lưu **mọi** tin nhắn 1-1/nhóm cùng ảnh và tệp, phục vụ các thiết bị client, và có webapp quản trị.
- **`zl-app`** là app nhắn tin cho Linux (làm trước), sau đó Windows, rồi Android. App chỉ nói chuyện với `zl-server` qua Tailscale, không bao giờ gọi thẳng tới Zalo.

## Cấu trúc

| Đường dẫn | Vai trò |
|---|---|
| `crates/zl-proto` | Kiểu dữ liệu giao thức client ↔ server (postcard qua WebSocket) |
| `crates/zalo-core` | Lõi giao thức Zalo: đăng nhập QR, phiên, WebSocket, tin nhắn, reaction, bình chọn, cuộc gọi |
| `crates/zl-server` | Server + webapp quản trị (`web/admin`, nhúng vào binary) |
| `crates/zl-client-core` | Logic client dùng chung cho mọi nền tảng |
| `crates/zl-app` | App Slint |
| `vendor/apk` | crate `apk` 0.4 đã vá (thêm `<service>` cho Android) |

## Build & chạy

Địa chỉ server điền sẵn trong app: tạo `local.env` (không commit) với `ZL_DEFAULT_SERVER=http://<máy>.<tailnet>.ts.net`;
`build-msi.sh`/`build-apk.sh` sẽ đọc nó. Cấu hình server: chép `zl-sv.example.toml` thành `zl-sv.toml`.

```sh
export PATH=$HOME/.cargo/bin:$PATH     # rustup stable (≥ 1.97, cần cho wasmtime)
cargo test --workspace --exclude zl-app
cargo run -p zl-server                 # http://127.0.0.1:7788/admin/
cargo run -p zl-app                    # app Slint (build nặng)
```

## API cho app (qua tailnet)

Mọi app chỉ nói chuyện với server, xác thực bằng **mã thiết bị** tạo ở trang quản trị → Thiết bị.

| Kênh | Mô tả |
|---|---|
| `GET /ws` | WebSocket nhị phân `zl-proto` (postcard). Frame đầu: `Hello{proto_version, device_token, last_seq}`; server trả `Welcome`, rồi gửi bù sự kiện sau `last_seq` (hoặc `Snapshot`), rồi đẩy realtime. Server nhận client **v1 và v2**; client v1 không bao giờ nhận biến thể sự kiện mới (`Event::known_to`). |
| Lệnh v1 | `ListThreads`, `LoadHistory`, `SendText` (trích dẫn, @nhắc tên trong nhóm), `SendSticker`, `SendAttachments`, `React`, `Recall`, `MarkRead`, `Typing`, `FetchMediaNow`. Lệnh gửi idempotent theo `client_msg_id`. |
| Lệnh v2 – hội thoại | `SetPinned`, `SetMuted`, `SetArchived` (lưu trữ do server giữ), `MarkUnread`, `DeleteThread`, `ListArchived`, `OpenThread` (chat mới từ danh bạ). |
| Lệnh v2 – tin nhắn | `Forward`, `DeleteForMe`, `PinMessage`, `ListPinned`, `Search` (không dấu, toàn bộ lịch sử trên server), `GetExtras` (trích dẫn, uid người gửi, @nhắc tên). |
| Lệnh v2 – nhóm, danh bạ | `ListContacts`, `FindUser` (số điện thoại), `GroupInfo`, `CreateGroup`, `AddMembers`, `RemoveMembers`, `SetAdmins`, `TransferOwner`, `RenameGroup`, `LeaveGroup`, `DisbandGroup`, `SetGroupLink`, `UpdateGroupSettings` (chỉ trưởng/phó gửi tin = kênh thông báo, duyệt thành viên…). Endpoint Zalo nằm ở `crates/zl-server/src/zapi.rs`. |
| Lệnh v2 – nhãn dán | `StickerPacks`, `Stickers` (theo bộ hoặc từ khóa). |
| Sự kiện v2 | `ThreadRemoved`, `ArchivedChanged`, `MessageDeleted`, `PinsChanged`, `GroupChanged`; `Typing` (seq 0, không ghi log). |
| `POST /api/upload?name=<tên tệp>` | Body là nội dung tệp (≤ 1 GB), header `Authorization: Bearer <mã>`. Trả `{"upload_id"}` để dùng với `SendAttachments`. |
| `GET /api/media/{msg_id}/{thumb\|original}` | Tệp media đã tải về server (hỗ trợ Range). `409` + trạng thái nếu chưa sẵn sàng. |
| `GET /api/img?url=<URL CDN Zalo>` | Avatar, nhãn dán, icon bộ nhãn: server tải một lần rồi cache ở `media/img/`. Chỉ nhận host của Zalo (`zadn.vn`, `zdn.vn`, `zaloapp.com`, `zalo.me`, `zalo.vn`). |

## Độ đầy đủ khi nhận tin

Ngoài tin mới, server còn áp vào tin đã lưu: **thu hồi** của người khác (`chat.undo`), **reaction** của
mọi người (frame 612, chống lặp theo id sự kiện, sổ `reactors`), trạng thái **ghim/tắt thông báo**
và **avatar** lấy từ Zalo mỗi lần đối soát (10 phút).


1. Mỗi frame WebSocket được ghi nguyên văn vào `raw_frames` **cùng transaction** với cursor hàng đợi offline của Zalo (`queue_cursors`); khởi động lại sẽ kéo tiếp từ cursor, không mất, không lặp.
2. Frame đã ghi nhưng chưa tách xong (server sập giữa chừng) được tách lại lúc khởi động (`parsed = 0`).
3. Đối soát HTTP (`getLastMsgs`) khi kết nối lại và mỗi 10 phút.
4. Trùng lặp bị loại theo `msg_id`.
5. Zalo trả lỗi xác thực (600/-102) → server kiểm tra lại phiên, nếu hết hạn thì báo lên trang quản trị và app.

## Media

Ảnh, video, thoại, tệp được tải về `~/.local/share/zl-sv/media/` vì link CDN của Zalo hết hạn.
Thumbnail và tin thoại luôn tải; bản gốc theo cài đặt (trang quản trị → Cài đặt):
**Tự động** (Wi-Fi mới tải, 4G/hotspot chỉ thumbnail — đọc `Metered` của NetworkManager),
**Luôn tải**, hoặc **Chỉ thumbnail**. App bấm vào ảnh/tệp sẽ yêu cầu tải ngay (`FetchMediaNow`).

## App Linux

```sh
cargo build --release -p zl-app
./target/release/zl-app
```
Lần đầu nhập địa chỉ server (`http://zl-server.your-tailnet.ts.net`) và mã thiết bị; cấu hình lưu ở
`~/.config/zl-sv/client.toml` (quyền 600), cache media ở `~/.cache/zl-sv/media/`.

## App Android

Build trên Linux x86_64: clang của NDK trong `~/Android/android-ndk-*` + sysroot NDK **r30**
(`.android-sdk`, tải bằng `fetch-sdk.py`, cần vì Skia build sẵn dùng libc++ r30), `android.jar`/`d8.jar`,
và crate `apk` để đóng gói + ký v2 (`crates/zl-apk`).

```sh
python3 tools/android/fetch-sdk.py .android-sdk   # một lần (~150 MB: sysroot r30 aarch64+x86_64, jar)
tools/android/build-apk.sh                        # → target/zl-sv.apk (arm64, điện thoại)
tools/android/build-apk.sh release x86_64         # → target/zl-sv-x86_64.apk (emulator)
```

- Khóa ký: `~/.config/zl-sv/android-signing.pem` (0600, KHÔNG commit). Mất khóa = phải gỡ app để cài bản mới.
- minSdk 28 (Android 9), targetSdk 34.
- Máy Android phải ở cùng tailnet (cài Tailscale) để tới server.
- Có trên Android: nút Back (đóng lớp trên cùng → về danh sách), chọn ảnh/video trong máy để gửi
  (quyền đọc ảnh hỏi khi mở), thông báo tin mới khi app đang chạy (quyền thông báo hỏi lúc mở app),
  mở liên kết bằng trình duyệt, lưu tệp vào `Download/zl-sv` rồi mở bằng app xem tệp.
- Chưa có: chạy nền khi app bị hệ thống dừng (cần Service Java), gửi tệp không phải ảnh/video trên Android.

## Xem trước giao diện không cần màn hình

```sh
cargo run -p zl-app --example ui_preview -- /tmp/shots   # render các màn hình với dữ liệu giả ra PNG
```
