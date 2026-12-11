import { sveltekit } from '@sveltejs/kit/vite';
import tailwindcss from '@tailwindcss/vite';
import { defineConfig } from 'vite';

// Where to forward `/fhir`, `/health`, `/psep`, and `/api` during `vite dev`.
// Docker Compose sets this to `http://core:8080`; local dev falls back to
// localhost. Vite reads it at config time (server-side only).
const proxyTarget = process.env.VITE_PROXY_TARGET ?? 'http://127.0.0.1:8080';

export default defineConfig({
  plugins: [
    tailwindcss(),
    sveltekit({
      // SvelteKit 3.x: config is passed inline.
      adapter: (await import('@sveltejs/adapter-node')).default(),
      extensions: ['.svelte'],
      // SvelteKit 3 deprecated the built-in `$lib` alias. Re-add it here so
      // existing imports keep working — `svelte-kit sync` writes these paths
      // into the generated `node_modules/$app/tsconfig.json`, so svelte-check
      // / tsserver can resolve them.
      alias: {
        $lib: 'src/lib',
      },
    }),
  ],
  server: {
    port: 5173,
    proxy: {
      // Forward API calls to the patientspace-core Rust binary.
      '/fhir': proxyTarget,
      '/health': proxyTarget,
      '/psep': proxyTarget,
      '/api': proxyTarget,
    },
  },
});
