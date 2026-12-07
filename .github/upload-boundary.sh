#!/usr/bin/env bash
set -euo pipefail

# All application-owned host-to-GPU ingress belongs to yarugc-upload.
# GPU-to-GPU copies, buffer allocation without data and readback are allowed.
if rg -n -U --glob '*.rs' --glob '!yarugc-upload/**' --glob '!target/**' \
    '(\.|::)(write_buffer|write_texture|create_buffer_init|create_texture_with_data|write_buffer_with|copy_external_image_to_texture|get_mapped_range_mut)\s*\(' .; then
    echo 'Route host GPU uploads through yarugc-upload.' >&2
    exit 1
else
    test "$?" -eq 1
fi
