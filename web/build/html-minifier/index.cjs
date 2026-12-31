// html-webpack-plugin 5 requires a CommonJS minify function and awaits its result.
// The maintained ESM package combines the plugin's two default type switches.
exports.minify = async (html, options = {}) => {
  const { minify } = await import('html-minifier')
  const { removeScriptTypeAttributes, removeStyleLinkTypeAttributes, ...settings } = options
  if (removeScriptTypeAttributes && removeStyleLinkTypeAttributes) {
    settings.removeDefaultTypeAttributes = true
  }
  return minify(html, settings)
}
