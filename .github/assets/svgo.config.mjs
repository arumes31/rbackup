// Turns off every step that breaks an animation, the light palette or screen readers.
export default {
  multipass: true,
  js2svg: { pretty: true, indent: 2 },
  plugins: [
    {
      name: 'preset-default',
      params: {
        overrides: {
          cleanupIds: false, // aria-labelledby
          convertColors: false, // build-light-svgs.py matches the hex colours
          inlineStyles: false,
          minifyStyles: false,
          removeHiddenElems: false, // the caret is transparent until it blinks
          removeUnknownsAndDefaults: { keepRoleAttr: true },
          // animated shapes move relative to the transform of their group
          collapseGroups: false,
          moveGroupAttrsToElems: false,
        },
      },
    },
  ],
};
