// Anchor-based router link: same attribute order as the reference build (className,
// href, then the rest). `onClick` is destructured so a caller's `undefined` cannot
// overwrite the handler through the spread.
import { useRouter } from "./router.js";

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
