#!/usr/bin/env bash
# Generate data constants in the private build stage. There are no sidecar
# files at runtime, and no platform-specific assembler is needed.
set -euo pipefail
models=${1:?provide the model directory}
output=${2:?provide a Blood output file}
{
    printf '%s\n\n' 'namespace shadowroom.engine'
    printf 'pub const YUNET_BASE64: str = "'
    base64 --wrap=0 "$models/face_detection_yunet_2023mar.onnx"
    printf '"\npub const FACE_MESH_BASE64: str = "'
    base64 --wrap=0 "$models/face_landmarks_detector.tflite"
    printf '"\n'
} >"$output"
