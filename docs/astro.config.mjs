import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

export default defineConfig({
  base: '/docs',
  integrations: [starlight({
    title: 'Trill',
    logo: {
      light: './src/assets/trill-logo-horizontal-light.svg',
      dark: './src/assets/trill-logo-horizontal-dark.svg',
      replacesTitle: true,
    },
    favicon: '/favicon.svg',
    customCss: ['./src/styles/trill.css'],
    sidebar: [
      { label: 'First listen', items: ['server', 'android', 'tv', 'opensubsonic'] },
      { label: 'Around the house', items: ['rooms', 'books', 'classical', 'announcements', 'medic', 'preferences', 'home-assistant'] },
      { label: 'Reference', items: ['releases', 'containers', 'troubleshooting'] },
    ],
  })],
});
