// <img> with the attribute set the reference build produced for an unoptimized
// (no image optimizer) deployment: no srcset, `sizes` dropped, `data-nimg="1"`,
// and `color: transparent` underneath the caller's style.
import { useRef, useLayoutEffect } from "react";

export default function Image({
  src, alt, width, height, className, style, priority, fill, unoptimized, sizes,
  quality, placeholder, blurDataURL, onError, onLoad, fetchPriority, ...rest
}) {
  const ref = useRef(null);
  // ponytail: only replays the src for the error path. Add placeholder/blur plumbing
  // if a component ever passes `placeholder`.
  useLayoutEffect(() => {
    if (onError && ref.current) ref.current.src = ref.current.src;
  }, [onError, src]);

  return (
    <img
      {...rest}
      ref={ref}
      src={typeof src === "string" ? src : src?.src}
      alt={alt}
      width={width}
      height={height}
      className={className}
      style={{ color: "transparent", ...style }}
      loading={priority ? undefined : "lazy"}
      decoding="async"
      data-nimg="1"
      onError={onError}
      onLoad={onLoad}
    />
  );
}
