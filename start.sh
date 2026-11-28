docker stop 5router
docker rm 5router
docker build -t 5router .
docker run -d --name 5router -p 60606:60606 --env-file .env -v 5router-data:/app/data 5router
