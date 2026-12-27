import { apiFetch } from "@/lib/api";
import type { NodeResults } from "@/lib/data";
import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";

const REQUIRED_FACETS = [
  "country",
  "type",
  "network",
  "ipSource",
  "ipAttributes",
  "media",
] as const;

function isValidResults(body: unknown): body is NodeResults {
  if (!body || typeof body !== "object") return false;
  const data = body as Record<string, unknown>;
  const facets = data.facets as Record<string, unknown> | undefined;
  return (
    Array.isArray(data.nodes) &&
    data.nodes.every(
      (node: unknown) =>
        node !== null && typeof node === "object" && !Array.isArray(node),
    ) &&
    !!data.summary &&
    !!facets &&
    typeof facets === "object" &&
    REQUIRED_FACETS.every((key) => Array.isArray(facets[key])) &&
    (facets.source === undefined || Array.isArray(facets.source)) &&
    Number.isSafeInteger(data.page) &&
    (data.page as number) >= 1 &&
    Number.isSafeInteger(data.limit) &&
    (data.limit as number) >= 1
  );
}

type ResultsCallbacks = {
  onLoaded?: (body: NodeResults, background: boolean) => void;
  onFailed?: (background: boolean) => void;
};

export function useResults(url: string, callbacks: ResultsCallbacks = {}) {
  const [results, setResults] = useState<NodeResults | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const previousJson = useRef<string | null>(null);
  const activeRequest = useRef<AbortController | null>(null);
  const requestPending = useRef(false);
  const pollFailures = useRef(0);
  const nextPollAt = useRef(0);
  const callbacksRef = useRef(callbacks);
  callbacksRef.current = callbacks;

  const load = useCallback(
    async (announce = false, background = false) => {
      if (
        background &&
        (document.hidden ||
          requestPending.current ||
          Date.now() < nextPollAt.current)
      )
        return;
      requestPending.current = true;
      activeRequest.current?.abort();
      const controller = new AbortController();
      activeRequest.current = controller;
      if (!background) setLoading(true);
      try {
        const response = await apiFetch(url, {
          cache: "no-store",
          signal: controller.signal,
        });
        const body: unknown = await response.json();
        if (controller.signal.aborted) return;
        if (!response.ok) {
          const message = (body as { error?: string } | null)?.error;
          throw new Error(message || "读取失败，请稍后重试");
        }
        if (!isValidResults(body)) throw new Error("接口返回的节点数据格式无效");
        pollFailures.current = 0;
        nextPollAt.current = 0;
        const serialized = JSON.stringify(body);
        if (serialized !== previousJson.current) {
          previousJson.current = serialized;
          setResults(body);
        }
        callbacksRef.current.onLoaded?.(body, background);
        setError("");
        if (announce) toast.success("已刷新可用节点");
      } catch (cause) {
        if (!controller.signal.aborted) {
          pollFailures.current = Math.min(pollFailures.current + 1, 4);
          nextPollAt.current =
            Date.now() + Math.min(5000 * 2 ** pollFailures.current, 60000);
          if (!background) {
            previousJson.current = null;
            setResults(null);
            callbacksRef.current.onFailed?.(false);
          }
          setError(
            cause instanceof Error ? cause.message : "无法连接服务，请稍后重试",
          );
        }
      } finally {
        if (activeRequest.current === controller) {
          requestPending.current = false;
          setLoading(false);
        }
      }
    },
    [url],
  );

  useEffect(() => {
    void load();
    const timer = window.setInterval(() => void load(false, true), 5000);
    return () => {
      window.clearInterval(timer);
      activeRequest.current?.abort();
    };
  }, [load]);

  return { results, loading, error, load };
}