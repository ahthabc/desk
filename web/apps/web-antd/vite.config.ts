import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import vue from '@vitejs/plugin-vue';
import { defineConfig } from 'vite';

// 开发端与生产端使用相同的 Secure Cookie 和 Origin 校验。
export default defineConfig(({ command }) => {
  const cert = resolve(import.meta.dirname, '../../.certs');
  return {
    plugins: [vue()],
    server:
      command === 'serve'
        ? {
            host: '127.0.0.1',
            port: 5666,
            strictPort: true,
            https: { key: readFileSync(cert + '/key.pem'), cert: readFileSync(cert + '/cert.pem') },
            proxy: { '/api': { target: 'http://127.0.0.1:5667', changeOrigin: false } },
          }
        : undefined,
    build: { target: 'es2022', license: { fileName: 'third-party-licenses.txt' } },
  };
});
