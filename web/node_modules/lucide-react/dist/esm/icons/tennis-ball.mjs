import createLucideIcon from '../createLucideIcon.mjs';

const __iconData = {
  name: "tennis-ball",
  size: 24,
  node: [
    ["circle", { cx: "12", cy: "12", r: "10", key: "1mglay" }],
    ["path", { d: "M2 12A10 10 0 0012 2", key: "1g500d" }],
    ["path", { d: "M22 12a10 10 0 00-10 10", key: "1g67my" }]
  ]
};
__iconData.node;
const TennisBall = createLucideIcon(__iconData);

export { __iconData, TennisBall as default };
//# sourceMappingURL=tennis-ball.mjs.map
