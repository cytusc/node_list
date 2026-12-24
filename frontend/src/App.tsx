import { lazy, Suspense } from "react";
import { Toaster } from "sonner";
import { AuthGate } from "@/components/auth-gate";
import { useTheme } from "@/lib/theme";

const Explorer = lazy(() => import("@/pages/Explorer"));
const Services = lazy(() => import("@/pages/Services"));
const Settings = lazy(() => import("@/pages/Settings"));

function currentPage() {
  const path = window.location.pathname;
  if (path === "/services") return <Services />;
  if (path === "/settings") return <Settings />;
  return <Explorer />;
}

export default function App() {
  const { dark } = useTheme();
  return (
    <AuthGate>
      <Suspense
        fallback={
          <div className="p-8 text-muted-foreground" role="status">
            正在加载页面…
          </div>
        }
      >
        {currentPage()}
      </Suspense>
      <Toaster
        position="bottom-right"
        theme={dark ? "dark" : "light"}
        richColors
        closeButton
      />
    </AuthGate>
  );
}