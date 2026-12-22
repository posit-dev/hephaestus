import commonjs from '@rollup/plugin-commonjs';
import { nodeResolve } from '@rollup/plugin-node-resolve';
import terser from '@rollup/plugin-terser';

export default {
  input: 'entry.js',
  output: { file: '../ui/vendor/codemirror-yaml.js', format: 'es' },
  plugins: [nodeResolve({ browser: true }), commonjs(), terser()],
};
