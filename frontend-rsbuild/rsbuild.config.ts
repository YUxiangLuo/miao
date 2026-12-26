import { defineConfig } from '@rsbuild/core';
import { pluginSolid } from '@rsbuild/plugin-solid';

// 开发时显式选择隔离后端，避免误连本机运行的 Harbor。
const harborApiTarget = process.env.HARBOR_API;

// Docs: https://rsbuild.rs/config/
export default defineConfig(({ command }) => ({
  plugins: [pluginSolid()],
  source: {
    entry: {
      index: './src/main.tsx',
    },
  },
  html: {
    template: './index.html',
    // inlineScripts 内联后 defer 无效，脚本必须注入 body 末尾，
    // 否则在 <head> 解析阶段就执行，#root 尚不存在。
    inject: 'body',
  },
  output: {
    // dev 服务从内存出页面，清 dist 只会把嵌进二进制的构建产物抹掉（cargo 编译依赖它）；
    // 仅 build 时清理
    cleanDistPath: command === 'build',
    dataUriLimit: 100_000_000,
    distPath: {
      root: '../public',
    },
    inlineScripts: true,
    inlineStyles: true,
  },
  server: {
    // 避免 localhost 优先解析到 ::1 后，浏览器无法连接开发服务器。
    host: '127.0.0.1',
    proxy: harborApiTarget
      ? {
          '/api': {
            target: harborApiTarget,
            changeOrigin: false,
            ws: true,
          },
        }
      : undefined,
  },
}));
