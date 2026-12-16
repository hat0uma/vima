# 公開・リリース時の確認

- 公開に切り替えると過去の Actions ログも閲覧可能になります。公開前に Git 履歴、ログ、既存リリースを確認してください。
- 公開後は [Actions 設定](https://github.com/hat0uma/vima/settings/actions) で外部コントリビューター全員のワークフロー実行に承認を求めます。非公開の間はこの項目を設定できません。設定値は次のコマンドで確認できます。

  ```sh
  gh api repos/hat0uma/vima/actions/permissions/fork-pr-contributor-approval --jq .approval_policy
  # all_external_contributors
  ```

- 外部 PR の実行を承認する前に、ワークフローに加えてビルドスクリプトとテストの差分も確認してください。書き込み権限は main への push 後のリリース処理に限定します。
- 依存関係の更新時には [第三者の権利表示](../THIRD-PARTY.md) と [ライセンス一覧](../licenses/) を更新してください。Rust はロック済みクレートの配布物を、Neovim は固定したコミットの `cmake.deps/deps.txt` と同梱ソースを参照します。WebView2 はクレートに含まれるローダーと同じ版の NuGet パッケージの LICENSE と NOTICE を使います。
- 公開するバイナリと同じコミットの `neovim-source.zip` をリリースに添付します。以前の配布物を公開する場合も、それぞれのバージョンに対応するソースと権利表示を確認してください。
