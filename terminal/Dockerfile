# syntax=docker/dockerfile:1
# Builds both the Next.js dashboard (default target) and the Telegram bot
# (`bot` target) from the same image, since they share one package.json.

FROM node:22-slim AS deps
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci

FROM deps AS build
WORKDIR /app
COPY . .
RUN npm run build

# ---- Dashboard runtime ------------------------------------------------------
FROM node:22-slim AS dashboard
WORKDIR /app
ENV NODE_ENV=production
RUN useradd --system --no-create-home --shell /usr/sbin/nologin radar
COPY --from=build /app/.next/standalone ./
COPY --from=build /app/.next/static ./.next/static
USER radar
EXPOSE 3000
CMD ["node", "server.js"]

# ---- Telegram bot runtime ----------------------------------------------------
FROM node:22-slim AS bot
WORKDIR /app
ENV NODE_ENV=production
RUN useradd --system --no-create-home --shell /usr/sbin/nologin radar
COPY --from=deps /app/node_modules ./node_modules
COPY package.json ./
COPY bot ./bot
COPY lib ./lib
USER radar
CMD ["npx", "tsx", "bot/telegram.ts"]
