# 若若通用遊戲助手

常駐在系統匣的 Windows 小工具。

## 功能

**滑鼠**
- 暴衝過濾：實體滑鼠單筆移動大得不合理就丟掉（無線滑鼠訊號異常時游標不亂跳）。
- 防止連點：按鍵放開後極短時間內又按下，視為微動彈跳丟掉（門檻可調，預設 50 毫秒）。
- 暴衝過濾與防止連點可各自選擇套用在整個電腦（預設），或只在清單中的程式於最前面時。
- 遊戲中鎖定滑鼠：清單中的遊戲在最前面時，游標只能在遊戲畫面內移動。清單可自由增減。

**LOL**
- 記錄誰在什麼時候邀請你，可推送到 Discord Webhook。
- 海克斯大亂鬥：查詢國服海克斯勝率。
- （預設關閉）遊戲內三選一疊加：依目前角色顯示勝率，最高綠、最低紅、其餘白。

## 安裝

到 [Releases](https://github.com/liowoir/RuoRuoGameHelper/releases/latest) 下載 `RuoRuoGameHelper.exe`，放在一個固定的資料夾後執行。
設定與記錄檔都存在程式旁邊。程式會自己從這裡檢查並安裝新版（可在「設定」分頁關閉；遊戲執行中不更新）。

## 注意

- 遊戲內疊加會讀取螢幕畫面並在遊戲上方顯示資訊。Riot 對這類第三方工具有限制，**開啟前請自行評估帳號風險**。
- 本專案與 Riot Games 無關，Riot Games 不為本專案背書。
- Discord Webhook 網址等同密碼，只存在你電腦上的 `config.json`，請勿分享。

## 資料來源

- 海克斯勝率：[Hexdata](https://hexdata.com.cn)、[AramHex](https://aramhex.com)
- 各英雄的海克斯勝率：[czgreat/aramhex-data](https://github.com/czgreat/aramhex-data)（CC BY-NC 4.0，非商業用途）

數據為國服統計，僅供參考。

## 自行編譯

```
cargo build --release
```
