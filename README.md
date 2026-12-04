# ae-bpm-grid

After Effects のタイムラインに、BPM に合わせた拍と小節の線を重ねる ExtendScript 用 DLL と JSX。
線はレイヤーバーの上には出ず、背景の部分にだけ出る。Windows 版 AE 24 以降向け (26.3 で確認)。

## 使い方

`cargo build --release` でできる `target/release/bpm_grid.dll` を、次の名前で置く。

```
BPM_Grid.jsx            (jsx/BPM_Grid.jsx)
BPM Grid Assets/
  BPMGrid.dll
```

AE の File > Scripts > Run Script File から `BPM_Grid.jsx` を実行する。
`Scripts/ScriptUI Panels` に置けば、Window メニューからドッキングパネルとして開ける。

## 注意

AE の非公開の内部関数を呼んでいる。対応できない版では `unsupported` か `no-view` を返して何もしないが、動作は保証しない。
