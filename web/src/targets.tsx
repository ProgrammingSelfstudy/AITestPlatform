import { Tag } from "antd";

/** 用例运行在哪一端；和服务端的编码一致 */
export type Target = "android_app" | "ios_app" | "android_web" | "ios_web";

export const TARGET_META: Record<Target, { text: string; color: string }> = {
  android_app: { text: "安卓 App", color: "green" },
  ios_app: { text: "iOS App", color: "blue" },
  android_web: { text: "安卓网页", color: "cyan" },
  ios_web: { text: "iOS 网页", color: "geekblue" },
};

export const TARGETS = Object.keys(TARGET_META) as Target[];

export const isWeb = (t: Target) => t === "android_web" || t === "ios_web";
export const isIos = (t: Target) => t === "ios_app" || t === "ios_web";

export const targetText = (t: Target | string | undefined) => (t ? TARGET_META[t as Target]?.text ?? t : "—");

/** 下拉和勾选里的写法：iOS 网页在 iOS 模拟器的 Safari 里跑；iOS App 还不能执行，直接标出来 */
export const targetOptions = TARGETS.map((t) => ({
  value: t,
  label: t === "ios_app" ? `${TARGET_META[t].text}（暂不能执行）` : t === "ios_web" ? `${TARGET_META[t].text}（iOS 模拟器）` : TARGET_META[t].text,
}));

export function TargetTags({ targets }: { targets: Target[] }) {
  return <>{targets.map((t) => <Tag key={t} color={TARGET_META[t].color}>{TARGET_META[t].text}</Tag>)}</>;
}
