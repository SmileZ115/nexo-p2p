# Diretório do Janjinha

O Cloudflare Worker reserva nomes de usuário no D1 após validar a assinatura Ed25519 da identidade Iroh. Cada nome pertence a uma chave. A identidade privada fica no Janjinha.

Os convites são cifrados no desktop com AES-256-GCM e expiram após 15 minutos. O D1 recebe um identificador de consulta derivado da palavra-chave, uma etiqueta opaca e o conteúdo cifrado. A palavra-chave compartilhada fica com os participantes. O Worker não transporta mensagens diretas, arquivos ou mídia.

## Rotas

- `GET /health` verifica a disponibilidade.
- `POST /v1/users/register` valida a assinatura de `register_user:<username>:<publicKey>:<timestamp>`. A chave e a assinatura usam hexadecimal, e o timestamp usa milissegundos.
- `GET /v1/users/lookup?username=<username>` consulta a chave pública.
- `POST /v1/invites` armazena o convite cifrado com o prazo informado em `ttlSeconds`.
- `GET /v1/invites/lookup?keyword=<keyword>` retorna o convite enquanto estiver válido.

## Publicar

1. Crie um banco **D1** no Cloudflare. No GitHub, salve `CLOUDFLARE_API_TOKEN` e `CLOUDFLARE_ACCOUNT_ID` como secrets do repositório. O token precisa de acesso de edição ao Workers e ao D1.
2. Em **Actions**, abra **Publicar diretório do Janjinha**, clique em **Run workflow** e informe o ID do banco e o nome do Worker. O workflow aplica o esquema do D1 e publica o Worker.
3. Cole a URL que o Wrangler retornar em **Configurações → Geral → Configurações avançadas → Diretório de contas e convites**, ou defina `JANJINHA_DIRECTORY_URL` no ambiente. Para recompilar o desktop com uma URL padrão, defina essa variável também no ambiente do Cargo.

Você também pode copiar `wrangler.toml.example` para `wrangler.toml`, preencher o ID do banco e executar `npx wrangler d1 execute janjinha-directory --remote --file schema.sql` e `npx wrangler deploy` dentro desta pasta.

Para testar as regras sem uma conta Cloudflare, use Node.js 24 e execute `node --test directory/test.mjs` na raiz do repositório.
