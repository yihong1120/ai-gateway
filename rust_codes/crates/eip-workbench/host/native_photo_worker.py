"""Isolated codec process for the native renderer. Only HEIC/HEIF needs a host codec."""

import importlib.util
import io
import json
import sys
import warnings


def decode_heif(data, per_image, total, used):
    try:
        from PIL import Image
        from pillow_heif import register_heif_opener

        register_heif_opener()
    except Exception as exc:
        raise ValueError("伺服器缺少手機影像處理套件；請聯絡管理員") from exc
    try:
        with warnings.catch_warnings():
            warnings.simplefilter("error", Image.DecompressionBombWarning)
            with Image.open(io.BytesIO(data)) as image:
                if image.format not in {"HEIC", "HEIF"}:
                    raise ValueError(
                        "圖片格式不支援；請使用 JPG、PNG、WebP、HEIC 或 HEIF"
                    )
                if (
                    getattr(image, "is_animated", False)
                    or getattr(image, "n_frames", 1) != 1
                ):
                    raise ValueError("不支援動畫圖片；請上傳單張公文照片")
                w, h = image.size
                if not 1 <= w * h <= per_image:
                    raise ValueError(f"單張圖片超過 {per_image:,} 像素的安全處理上限")
                if used + w * h > total:
                    raise ValueError(f"圖片合計超過 {total:,} 像素的安全處理上限")
                # libheif applies the container's transforms. Pillow exposes
                # any residual TIFF orientation to the native pixel transform.
                orientation = image.getexif().get(274, 1)
                with image.convert("RGBA") as rgba:
                    return (
                        w,
                        h,
                        orientation if orientation in range(1, 9) else 1,
                        rgba.tobytes(),
                    )
    except (
        OSError,
        TypeError,
        Image.DecompressionBombWarning,
        Image.DecompressionBombError,
    ) as exc:
        raise ValueError(
            "有圖片無法辨識；請上傳原始 JPG、PNG、WebP、HEIC 或 HEIF 照片"
        ) from exc


if __name__ == "__main__":
    spec = importlib.util.spec_from_file_location("_gateway_document", sys.argv[1])
    engine = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(engine)
    try:
        engine.render_source_photos(sys.stdin.buffer.read().decode(), decode_heif)
    except ValueError as exc:
        print(json.dumps(str(exc)))
        sys.exit(2)
