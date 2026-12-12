import 'ant-design-vue/dist/reset.css';
import 'dayjs/locale/zh-cn';
import './style.css';
import { createApp } from 'vue';
import dayjs from 'dayjs';
import { pinia } from './desk/api';
import { router } from './router';
import App from './app.vue';

dayjs.locale('zh-cn');
createApp(App).use(pinia).use(router).mount('#app');
