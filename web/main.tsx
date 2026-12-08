// The browser entry `index.html` loads. The router draws everything else (`router.tsx`).

import { RouterProvider } from "@tanstack/react-router";
import { createRoot } from "react-dom/client";
import { router } from "./router.tsx";
import "./globals.css";

const container = document.getElementById("root");
if (container === null) throw new Error("index.html has no #root element");
createRoot(container).render(<RouterProvider router={router} />);
