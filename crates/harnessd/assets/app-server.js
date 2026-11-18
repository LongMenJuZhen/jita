// 容器内提供一个本地站点，用来承载可验证的 cookie / localStorage 登录状态。
// 真实场景里这些来自用户访问的网站；验收测试用本地页面模拟「登录过的站点」。
require('http').createServer((_req, res) => {
  res.setHeader('Content-Type', 'text/html; charset=utf-8');
  res.end('<!doctype html><html><body><h1>app</h1></body></html>');
}).listen(8080, '127.0.0.1', () => console.error('app server on 8080'));
