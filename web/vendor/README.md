# 前端第三方运行时（随仓库分发，避免依赖外部 CDN）

本目录只放构建期固定版本、运行时同源加载的前端库；不包含任何业务数据。

## jsQR 1.4.0（Apache-2.0）

- `jsqr.min.js`：二维码解码（原生 `BarcodeDetector` 不可用时的回退）。
- 来源：<https://registry.npmmirror.com/jsqr/-/jsqr-1.4.0.tgz>（`dist/jsQR.js` 压缩）。

## Tesseract.js 5.1.1（Apache-2.0）

「识字」模式的 OCR 引擎，全部文件本地同源提供，不请求任何第三方地址。

- `tesseract/tesseract.min.js`：主线程 UMD 入口（`window.Tesseract`）。
- `tesseract/worker.min.js`：Worker 脚本。
- `tesseract/tesseract-core-simd-lstm.wasm.js`：支持 SIMD 的浏览器使用的 WASM 内核（自包含，无需额外 `.wasm`）。
- `tesseract/tesseract-core-lstm.wasm.js`：不支持 SIMD 的旧 WebView 回退内核。
- `tesseract/LICENSE.tesseract-js.txt`：Tesseract.js Apache-2.0 许可全文。
- `tesseract/LICENSE.tesseract-core.txt`：tesseract.js-core Apache-2.0 许可全文。
- `tessdata/eng.traineddata.gz`：英文（数字/拉丁字母）识别模型，`4.0.0_best_int` 量化版（约 2.8 MB），Apache-2.0。

来源：

- <https://registry.npmmirror.com/tesseract.js/-/tesseract.js-5.1.1.tgz>
- <https://registry.npmmirror.com/tesseract.js-core/-/tesseract.js-core-5.1.1.tgz>
- <https://registry.npmmirror.com/@tesseract.js-data/eng/-/eng-1.0.0.tgz>（`4.0.0_best_int/eng.traineddata.gz`）

说明：

- 只在用户首次切到「识字」模式、或静态图片里读不到二维码时才懒加载，不进入首屏。
- 关闭扫码浮层时会 `terminate()` Worker 释放 WASM 内存；模型与内核带内容哈希无关的固定文件名，由浏览器长缓存。
- 升级版本时需同步替换上述文件并核对许可；不要把全量 `eng.traineddata`（约 10 MB）或其他语言模型加进来，除非确有需要。
