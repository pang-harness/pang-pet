import React from "react";
import ReactDOM from "react-dom/client";
// 设计令牌必须先于任何页面样式注入，保证 var(--p-*) 在整棵组件树可用
import "./components/theme.css";
import App from "./App";

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
