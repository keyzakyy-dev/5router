// next-route-announcer shim. Mirrors next/dist/client/components/app-router-announcer.js:
// a <next-route-announcer> container whose live region lives in a shadow root, so screen
// readers hear the new page title after a client-side navigation (Next skips the first load;
// so does this).
//
// Shadow content never serializes into page.content(), so the captured DOM still shows the
// same empty `<next-route-announcer style="position: absolute;"></next-route-announcer>` the
// App Router emits — no DOM or pixel delta.
import { useEffect, useRef } from "react";
import { useLocation } from "react-router-dom";

// Verbatim from Next (app-router-announcer.js getAnnouncerNode).
const LIVE_REGION_STYLE =
  "position:absolute;border:0;height:1px;margin:-1px;padding:0;width:1px;clip:rect(0 0 0 0);overflow:hidden;white-space:nowrap;word-wrap:normal";

export function RouteAnnouncer() {
  const containerRef = useRef(null);
  const regionRef = useRef(null);
  const previousTitle = useRef(undefined);
  const { pathname, key } = useLocation();

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    // Set through the CSSOM like Next does, so the attribute serializes as
    // `style="position: absolute;"` instead of React's `position:absolute`.
    container.style.cssText = "position:absolute";
    const existing = container.shadowRoot?.childNodes[0];
    if (existing) {
      regionRef.current = existing;
      return;
    }
    const region = document.createElement("div");
    region.ariaLive = "assertive";
    region.id = "__next-route-announcer__";
    region.role = "alert";
    region.style.cssText = LIVE_REGION_STYLE;
    container.attachShadow({ mode: "open" }).appendChild(region);
    regionRef.current = region;
  }, []);

  // Announce under the same rule Next uses: the page title, else the first h1.
  useEffect(() => {
    const region = regionRef.current;
    if (!region) return;
    const title = document.title || document.querySelector("h1")?.innerText || "";
    // First load is announced by the screen reader already.
    if (previousTitle.current !== undefined && previousTitle.current !== title) region.textContent = title;
    previousTitle.current = title;
  }, [pathname, key]);

  return <next-route-announcer ref={containerRef} />;
}
