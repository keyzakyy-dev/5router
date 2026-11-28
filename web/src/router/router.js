// React Router facade for the App Router API the dashboard was written against.
// Lives inside web/ so the SPA has no Next.js dependency.
import { useLocation, useNavigate, useParams as useRRParams, useSearchParams as useRRSearchParams } from "react-router-dom";

export function usePathname() {
  return useLocation().pathname;
}

const strip = (url) => (url.startsWith("#") ? url : url + "#");

export function useRouter() {
  const navigate = useNavigate();
  return {
    push: (url, opts) => navigate(strip(url), opts),
    replace: (url, opts) => navigate(strip(url), { ...opts, replace: true }),
    back: () => navigate(-1),
    forward: () => navigate(1),
    refresh: () => {},
    prefetch: () => {},
  };
}

export function useSearchParams() {
  const [params] = useRRSearchParams();
  return params;
}

export function useParams() {
  return useRRParams();
}

export function redirect(url) {
  if (typeof window !== "undefined") window.location.replace(url);
}

export function notFound() {
  throw new Error("ROUTE_NOT_FOUND");
}
