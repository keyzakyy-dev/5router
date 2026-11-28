// SPA entry. Provider order and body children (empty hidden div, page, route
// announcer) are fixed; rendered straight into <body> so the DOM has no wrapper.
import { StrictMode, Component, useLayoutEffect, useRef } from "react";
import { createRoot } from "react-dom/client";
import { BrowserRouter, Routes, Route, Navigate, Outlet, useLocation } from "react-router-dom";

import "material-symbols/outlined.css";
import "@/app/globals.css";
// next/font/google generated this variable on the reference document; the SPA carries
// the same rule and font-face list so `--font-inter` resolves identically.
import "@/app/font-vars.css";

import { ThemeProvider } from "@/shared/components/ThemeProvider";
import { RuntimeI18nProvider } from "@/i18n/RuntimeI18nProvider";
import { GoogleAnalytics } from "@/router/google-analytics.js";

import LoginPage from "@/app/login/page";
import LandingPage from "@/app/landing/page";
import CallbackPage from "@/app/callback/page";
import NotFound from "@/router/not-found.jsx";
import { RouteAnnouncer } from "@/router/route-announcer.jsx";
import { DashboardLayout } from "@/shared/components";

import { DashboardPage, EndpointPage, CLIToolsPage, ToolDetailPage } from "@/router/server-pages.jsx";
import BasicChatPage from "@/app/(dashboard)/dashboard/basic-chat/page";
import CombosPage from "@/app/(dashboard)/dashboard/combos/page";
import ConsoleLogPage from "@/app/(dashboard)/dashboard/console-log/page";
import MitmPage from "@/app/(dashboard)/dashboard/mitm/page";
import MediaKindPage from "@/app/(dashboard)/dashboard/media-providers/[kind]/page";
import MediaItemPage from "@/app/(dashboard)/dashboard/media-providers/[kind]/[id]/page";
import MediaComboPage from "@/app/(dashboard)/dashboard/media-providers/combo/[id]/page";
import MediaWebPage from "@/app/(dashboard)/dashboard/media-providers/web/page";
import ProfilePage from "@/app/(dashboard)/dashboard/profile/page";
import ProvidersPage from "@/app/(dashboard)/dashboard/providers/page";
import ProviderDetailPage from "@/app/(dashboard)/dashboard/providers/[id]/page";
import ProviderNewPage from "@/app/(dashboard)/dashboard/providers/new/page";
import ProxyPoolsPage from "@/app/(dashboard)/dashboard/proxy-pools/page";
import PxpipePage from "@/app/(dashboard)/dashboard/pxpipe/page";
import QuotaPage from "@/app/(dashboard)/dashboard/quota/page";
import SkillsPage from "@/app/(dashboard)/dashboard/skills/page";
import TokenSaverPage from "@/app/(dashboard)/dashboard/token-saver/page";
import TranslatorPage from "@/app/(dashboard)/dashboard/translator/page";
import UsagePage from "@/app/(dashboard)/dashboard/usage/page";
// Lives at src/app/dashboard/settings/pricing — outside the `(dashboard)` route group, so
// Next renders it with no dashboard layout (no sidebar).
import PricingPage from "@/app/dashboard/settings/pricing/page";


// `notFound()` throws the App Router's sentinel during render. Next swaps the segment for
// its default 404 inside the surrounding layout; do the same for the dashboard tree.
class NotFoundBoundary extends Component {
  state = { notFound: false };
  static getDerivedStateFromError(e) {
    return e?.message === "ROUTE_NOT_FOUND" ? { notFound: true } : null;
  }
  render() {
    return this.state.notFound ? <NotFound title="first" /> : this.props.children;
  }
}

function Root() {
  const { pathname, key, hash } = useLocation();

  // The App Router resets the scroll offset on every pathname change: it remounts the
  // changed segment, so both the document and any `overflow-y:auto` container under it
  // start at 0. react-router keeps the dashboard's scroll container mounted between
  // routes, so without this a push/pop from a tall page keeps the old offset — measured
  // at 600px retained vs 0 on the Next server. A `#fragment` is scrolled into view
  // instead (layout-router.js:156). Query-only changes are excluded: `scroll: false`
  // pushes (usage tabs, sort headers) intentionally keep the offset, matching Next.
  const prevPath = useRef(pathname);
  useLayoutEffect(() => {
    const pathChanged = prevPath.current !== pathname;
    prevPath.current = pathname;
    // Checked before the pathname guard: the browser's own fragment scroll runs at load,
    // before this client-rendered document has the target element, so a direct
    // `/dashboard/pxpipe#logs` would otherwise stay at the top (Next: inner 292, SPA: 0).
    if (hash) {
      document.getElementById(hash.slice(1))?.scrollIntoView();
      return;
    }
    if (!pathChanged) return;
    document.documentElement.scrollTop = 0;
    for (const el of document.querySelectorAll("*")) {
      if (el.scrollTop && /(auto|scroll)/.test(getComputedStyle(el).overflowY)) el.scrollTop = 0;
    }
  }, [pathname, hash]);

  return (
    <>
    <ThemeProvider>
      <RuntimeI18nProvider>
        <div hidden={true} />
        <Routes location={{ pathname, key }}>
          <Route path="/" element={<Navigate to="/dashboard" replace />} />
          <Route path="/login" element={<LoginPage />} />
          <Route path="/landing" element={<LandingPage />} />
          <Route path="/callback" element={<CallbackPage />} />
          {/* Every dashboard page is wrapped in DashboardLayout. */}
          <Route element={<DashboardLayout><NotFoundBoundary key={pathname}><Outlet /></NotFoundBoundary></DashboardLayout>}>
            <Route path="/dashboard" element={<DashboardPage />} />
            <Route path="/dashboard/endpoint" element={<EndpointPage />} />
            <Route path="/dashboard/basic-chat" element={<BasicChatPage />} />
            <Route path="/dashboard/cli-tools" element={<CLIToolsPage />} />
            <Route path="/dashboard/cli-tools/:toolId" element={<ToolDetailPage />} />
            <Route path="/dashboard/combos" element={<CombosPage />} />
            <Route path="/dashboard/console-log" element={<ConsoleLogPage />} />
            <Route path="/dashboard/mitm" element={<MitmPage />} />
            {/* App Router picks the static segment before the dynamic one. */}
            <Route path="/dashboard/media-providers/web" element={<MediaWebPage />} />
            <Route path="/dashboard/media-providers/combo/:id" element={<MediaComboPage />} />
            <Route path="/dashboard/media-providers/:kind" element={<MediaKindPage />} />
            <Route path="/dashboard/media-providers/:kind/:id" element={<MediaItemPage />} />
            <Route path="/dashboard/profile" element={<ProfilePage />} />
            <Route path="/dashboard/providers" element={<ProvidersPage />} />
            <Route path="/dashboard/providers/new" element={<ProviderNewPage />} />
            <Route path="/dashboard/providers/:id" element={<ProviderDetailPage />} />
            <Route path="/dashboard/proxy-pools" element={<ProxyPoolsPage />} />
            <Route path="/dashboard/pxpipe" element={<PxpipePage />} />
            <Route path="/dashboard/quota" element={<QuotaPage />} />
            <Route path="/dashboard/skills" element={<SkillsPage />} />
            <Route path="/dashboard/token-saver" element={<TokenSaverPage />} />
            <Route path="/dashboard/translator" element={<TranslatorPage />} />
            <Route path="/dashboard/usage" element={<UsagePage />} />
          </Route>
          {/* Outside `(dashboard)`: bare page, no sidebar. */}
          <Route path="/dashboard/settings/pricing" element={<PricingPage />} />
          <Route path="*" element={<NotFound />} />
        </Routes>
        <script />
      </RuntimeI18nProvider>
      <RouteAnnouncer />
    </ThemeProvider>
    {/* Last child of <body>, sibling of ThemeProvider. */}
    <GoogleAnalytics gaId="G-LC959F603F" />
    </>
  );
}

// Vite injects the entry module script into <body>; the reference document carries the
// page script between the tree and the route announcer instead. Drop the loader and let
// the tree above emit that slot itself.
document.querySelector('script[src^="/assets/"], script[src^="/src/main.jsx"]')?.remove();

createRoot(document.body).render(
  <StrictMode>
    <BrowserRouter>
      <Root />
    </BrowserRouter>
  </StrictMode>
);
