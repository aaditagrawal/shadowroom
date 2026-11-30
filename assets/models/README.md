# Bundled vision models

Closed-eye detection (`src/eyes.rs`) runs these two unmodified upstream model
files on the CPU, entirely on this computer. Nothing is downloaded at run time.
The application checks each file's BLAKE3 digest before loading it.

| File | Purpose | Upstream | License | SHA-256 |
| --- | --- | --- | --- | --- |
| `face_detection_yunet_2023mar.onnx` | Face boxes and five landmarks (YuNet) | [opencv_zoo `models/face_detection_yunet`](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet), trained in [libfacedetection.train](https://github.com/ShiqiYu/libfacedetection.train) | MIT, Copyright (c) 2020 Shiqi Yu; `LICENSE-YuNet-MIT.txt` | `8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4` |
| `face_landmarks_detector.tflite` | 478-point face mesh (MediaPipe Face Mesh V2, float16 weights) | `face_landmarks_detector.tflite` inside MediaPipe's [`face_landmarker.task`](https://storage.googleapis.com/mediapipe-models/face_landmarker/face_landmarker/float16/latest/face_landmarker.task) (SHA-256 of the `.task`: `64184e229b263107bc2b804c6625db1341ff2bb731874b0bcc2fe6544e0bc9ff`) | Apache License 2.0, Copyright The MediaPipe Authors; `LICENSE-MediaPipe-Apache-2.0.txt` | `c7d54204ce0448474c7f3fa9af494787c0965cbdd6f20fc72867e43046bd43d5` |

The `.tflite` file was extracted from the `.task` archive (a ZIP) without
modification. Neither model is retrained, quantized or converted by Shadowroom.
A small built-in interpreter reads them directly (`src/eyes/formats.rs`).

These model files keep their upstream licenses and are not relicensed under
Shadowroom's Apache-2.0 license. Packages copy this README and both license
texts to `licenses/models/`.
