import { useCallback, useState } from "react";
import { toast } from "sonner";
import { NodeDetailDialog } from "@/components/node-detail-dialog";
import { copyText } from "@/lib/clipboard";
import type { NodeRecord } from "@/lib/data";

export function useNodeDetail() {
  const [selected, setSelected] = useState<NodeRecord | null>(null);
  const clear = useCallback(() => setSelected(null), []);
  return { selected, open: setSelected, clear };
}

export function NodeDetail({
  selected,
  onClose,
  maxSpeed,
  speedTest,
  mediaCheck,
}: {
  selected: NodeRecord | null;
  onClose: () => void;
  maxSpeed: number;
  speedTest?: boolean;
  mediaCheck?: boolean;
}) {
  const onCopy = useCallback(async (text: string, source: HTMLElement) => {
    try {
      await copyText(text, source);
      toast.success("已复制到剪贴板");
    } catch {
      toast.error("复制失败，请手动选择并复制内容");
    }
  }, []);
  return (
    <NodeDetailDialog
      selected={selected}
      onClose={onClose}
      maxSpeed={maxSpeed}
      speedTest={speedTest}
      mediaCheck={mediaCheck}
      onCopy={(text, trigger) => void onCopy(text, trigger)}
    />
  );
}