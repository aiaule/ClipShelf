# PP-OCRv6 tiny

检测和识别模型来自 [RapidOCR v3.10.0](https://www.modelscope.cn/models/RapidAI/RapidOCR/files)。字典来自同版本的 Paddle 推理模型目录，也与 ONNX 识别模型内置字典核对。模型遵循 Apache 2.0。`LICENSE` 为 PaddleOCR 的许可文本。检测、识别、字典的 SHA-256 分别为

```
f42c0fbd294d95eac1a550e131b277dac97462c8025fa4b6c3cec1b7894bd3d5  det.onnx
e16e242de5937ad92609223f19bc2aff3727ee40b095f996907c24749bad251b  rec.onnx
c5cbe34ef40c29c4df07ed012bf96569cb69a2d2a01a07027e9f13cb832bd9cd  dictionary.txt
```

`sample.png` 是为测试生成的英文字母、数字、简体中文和繁体中文样图。
