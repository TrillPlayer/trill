export default {
  multipass: true,
  floatPrecision: 2,
  plugins: [
    { name: "preset-default", params: { overrides: { removeViewBox: false } } },
    "removeTitle",
    { name: "removeAttrs", params: { attrs: ["data-name"] } },
    "prefixIds",
  ],
};
