// React.lazy wrapper with a Suspense fallback honoured through `loading`.
import { lazy, Suspense, createElement } from "react";

export default function dynamic(loader, opts = {}) {
  const Lazy = lazy(() => loader().then((m) => ({ default: m.default ?? m })));
  const Loading = opts.loading;
  function DynamicComponent(props) {
    return createElement(
      Suspense,
      { fallback: Loading ? createElement(Loading, { isLoading: true, pastDelay: true }) : null },
      createElement(Lazy, props)
    );
  }
  DynamicComponent.displayName = "Dynamic";
  return DynamicComponent;
}
