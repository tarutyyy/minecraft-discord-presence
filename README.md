# minecraft-discord-presence

Linux の Minecraft Java 版を、Discord に公式の「Minecraft」として表示させる小さな常駐プログラムです。

Discord の公式検出リストにある「Minecraft」には、Windows と macOS の起動条件しかありません（2027年1月時点）。
そのため Linux では「java」と表示されます。
このプログラムは Minecraft の起動を見つけ、Discord のローカル IPC ソケットを通して、公式 Minecraft のアプリ ID で「プレイ中」と伝えます。

- Rust の標準ライブラリだけで動く
- 外部とは通信せず、ログイン情報も使わない
- Discord が後から起動しても、途中で再起動しても接続し直す

## 対応しているもの

| 種類 | 状態 |
|---|---|
| バニラ（公式ランチャー） | 動作確認済み |
| Fabric、Quilt | 検出対象だが、動作は未確認 |
| Forge、NeoForge | 未対応（`src/main.rs` の `MAIN_CLASSES` に起動クラスの追加が必要） |

## インストール

Rust 1.85 以上と、systemd 250 以上が必要です。

```bash
cargo build --release
install -Dm755 target/release/minecraft-discord-presence ~/.local/bin/minecraft-discord-presence
install -Dm644 -t ~/.config/systemd/user systemd/*.service
systemctl --user daemon-reload
```

`minecraft-launcher.service` は、公式ランチャーが `~/.local/opt/minecraft-launcher/minecraft-launcher` にある前提です。
違う場所にある場合は `ExecStart` を書き換えてください。

最後に、ランチャーの `.desktop` ファイルの `Exec` を次のように変えます。

```ini
Exec=systemctl --user start minecraft-launcher.service
```

## 仕組み

```
ランチャーのショートカット
   ↓
minecraft-launcher.service（ランチャーとゲーム）
   ↓ 一緒に起動し、両方終わると止まる
minecraft-discord-presence.service（Discord への通知）
```

- ランチャーを先に閉じても、ゲームが終わるまで表示は続きます。
- `minecraft-launcher.service` を手動で止めると、ゲームも終了します。
- ゲームは5秒ごとに探すので、起動直後は数秒だけ「java」と表示されることがあります。

ログは次のコマンドで見られます。

```bash
journalctl --user -u minecraft-discord-presence.service
```

## 開発

```bash
cargo test
```

このプログラムは非公式のもので、Discord、Mojang、Microsoft とは関係ありません。

## ライセンス

[MIT](LICENSE)
