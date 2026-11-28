// next/link shim — SPA equivalent of the App Router Link.
// Props are spread in the same order Next uses (className, href, then the rest) so the
// serialized attribute order stays byte-identical to the Next build.
import { useRouter } from "./navigation.js";

// `onClick` is destructured, not left in `rest`: a caller passing `onClick={undefined}`
// (Sidebar does) used to overwrite the shim's handler through the spread and React then
// attached nothing at all. Caller callbacks still run first and can cancel navigation
// with `preventDefault()`.
export default function Link({ href, className, children, replace, scroll, prefetch, onClick, ...rest }) {
  const router = useRouter();
  const target = typeof href === "string" ? href : href?.pathname || "/";
  const external = /^(https?:)?\/\//.test(target) || target.startsWith("mailto:");
  return (
    <a
      className={className}
      href={target}
      onClick={
        external
          ? onClick
          : (e) => {
              onClick?.(e);
              if (e.defaultPrevented) return;
              if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
              e.preventDefault();
              replace ? router.replace(target) : router.push(target);
            }
      }
      {...rest}
    >
      {children}
    </a>
  );
}
