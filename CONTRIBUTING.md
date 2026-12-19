# 参与贡献

欢迎提交缺陷报告、改进建议或 Pull Request。安全问题请按 [SECURITY.md](SECURITY.md) 私下报告。

1. 阅读 [构建说明](README.zh-CN.md#从源码构建)，安装本机对应的 Rust 和桌面依赖。首次运行请使用测试数据；开发实例会读取系统剪贴板，单独设置 `SYNCWAVE_HOME` 并不能隔离剪贴板。
2. 从默认分支创建主题分支，一次解决一个问题。不要夹带无关格式化、构建产物、私有环境配置或实际设备数据。依赖变化需一并更新 `src-tauri/Cargo.lock`。
3. 提交前执行：

   ```sh
   cargo test --locked --manifest-path src-tauri/Cargo.toml
   cargo build --release --locked --manifest-path src-tauri/Cargo.toml
   git diff --check
   ```

4. Linux 界面改动请运行 README 中的隔离冒烟测试。界面截图请使用模拟数据。协议、配对、历史和磁盘配额改动需增加回归测试，注意新旧版本兼容，不要自动删除接收目录中的文件。更新相关改动按[发布指南](docs/RELEASING.md)运行签名互通测试。
5. PR 中说明动机、行为变化、验证过的平台和未验证之处。请确认你有权以本项目的 [MIT 许可](LICENSE) 提交相关代码和资源，并注明第三方来源及许可。
